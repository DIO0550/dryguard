//! LSP サーバとの往復。要求と応答の対応付けと、ライフサイクル。
//!
//! **どこから読んでどこへ書くかを型引数にしてある。** 子プロセスのパイプでもバイト列でも
//! 同じ経路を通るので、サーバを起動せずに対応付けの振る舞いを確かめられる
//! (rules/tdd.md「`lsp` は『応答を受け取ってから先』を切り出す」)。

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

use lsp_types::notification::{
    DidCloseTextDocument, DidOpenTextDocument, Exit, Initialized, Notification as _, Progress,
};
use lsp_types::request::{
    CallHierarchyOutgoingCalls, CallHierarchyPrepare, ExecuteCommand, GotoDefinition,
    GotoImplementation, GotoTypeDefinition, HoverRequest, Initialize, References, Request as _,
    Shutdown, WorkDoneProgressCreate,
};
use lsp_types::{
    CallHierarchyItem, CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams,
    CallHierarchyPrepareParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverParams, InitializeResult, Location,
    PartialResultParams, ProgressParams, ProgressParamsValue, ProgressToken, ReferenceContext,
    ReferenceParams, ServerCapabilities, TextDocumentIdentifier, TextDocumentPositionParams, Uri,
    WorkDoneProgress, WorkDoneProgressCreateParams, WorkDoneProgressParams,
};
use serde_json::{Value, json};

use super::call_hierarchy::{self, CallHierarchyStart, CalleesOutcome};
use super::declaration_site::{
    self, DeclarationSite, DeclarationSiteOutcome, ImplementationOutcome,
};
use super::document::SourceDocument;
use super::framing::{self, FramingError};
use super::hover::{self, HoverOutcome};
use super::message::{
    self, METHOD_NOT_FOUND, MessageError, Payload, RequestId, ResponseFailure, ResponseOutcome,
    ServerMessage, ServerRequestId,
};
use super::project_membership::{
    self, PROJECT_INFO_COMMAND, ProjectMembershipOutcome, TSSERVER_REQUEST_COMMAND,
};
use super::references::{self, ReferencesOutcome};
use super::workspace::WorkspaceRoot;
use crate::source_position::SourcePosition;

/// `initialize` でサーバに名乗る名前。
const CLIENT_NAME: &str = "dryguard";

/// 落ち着いた答えを求めて尋ね直す回数の上限の既定。
///
/// 1 回目は読み込みの途中に当たりうる。2 回目はその読み込みが終わってからになる。
/// **3 回目でも作業に触れているなら、尋ねるたびに始まっている**ので、待っても
/// 答えは落ち着かない（`ReferencesOutcome::ServerStillWorking` /
/// `HoverOutcome::ServerStillWorking` / `CalleesOutcome::ServerStillWorking`）。
/// 尋ねている間に始まって終わった `query progress`（問い合わせ自身が始める作業）は、
/// 触れた作業に数えない。
pub(super) const SETTLED_ATTEMPTS: usize = 3;

/// LSP の `ContentModified`。rust-analyzer は読み込みが進んでいる間の要求に返す。
const CONTENT_MODIFIED: i64 = -32801;

/// sourcekit-lsp 固有の、サーバの読み込みが終わるまで応答を返さない要求。
const SYNCHRONIZE_METHOD: &str = "workspace/synchronize";

/// 落ち着きを待って尋ねる、宣言の場所を返す問い合わせ。
///
/// **メソッドの名前を文字列で受けない。** `settled_outcome_of` は関数ポインタを受けるので
/// 名前を閉じ込められず、名前から 1 往復の関数を選ぶことになる。文字列で比べると、
/// 想定外の名前が黙って片方の要求に化ける。
#[derive(Debug, Clone, Copy)]
enum SettledDeclarationQuery {
    /// `textDocument/definition`。
    Definition,
    /// `textDocument/implementation`。
    Implementation,
}

/// 宣言の場所を返す問い合わせ（definition / implementation）の、落ち着きを待った答え。
///
/// **null と「落ち着かなかった」を分ける。** どちらも場所を持たないが、前者はサーバの答えで、
/// 後者は答えを採らなかったこと（`DeclarationSiteOutcome::ServerStillWorking`）。
enum SettledDeclarationSites {
    /// 作業に触れていない答え。null なら `None`。
    Answered(Option<GotoDefinitionResponse>),
    /// 上限まで尋ね直しても、作業に触れない答えが返らなかった。
    ServerStillWorking,
}

/// LSP サーバとの往復。
///
/// 1 本のストリームを要求と応答が行き来するので、id の発番と対応付けをここが持つ。
/// 開いているドキュメントも、**接続が続く限りサーバと共有している状態**なのでここが持つ。
#[derive(Debug)]
pub(crate) struct Connection<R: BufRead, W: Write> {
    reader: R,
    writer: W,
    next_id: RequestId,
    open_documents: BTreeSet<Uri>,
    /// token を用意しただけで、始まりの通知がまだ来ていない作業。
    ///
    /// **待つ相手ではない**（始まらないまま捨てられることがある）。答えを信用してよいかの
    /// 判断にだけ使い、1 度尋ね直したら忘れる。
    prepared_progress: Vec<ProgressToken>,
    /// 始まりの通知が届き、終わりの通知がまだ来ていない作業。
    running_progress: Vec<ProgressToken>,
    /// 1 回尋ねている間に知らされた作業（token を用意する要求と、始まりの通知）の token。
    ///
    /// 始まって終わった作業は [`Self::running_progress`] から消えるので、尋ねている間に
    /// 何か起きたかはここで追う。**尋ねる直前に空にする。**
    ///
    /// **数ではなく token で持つ。** 用意された時点では題が分からず、問い合わせ自身の作業かは
    /// 始まりの通知で決まる。数から差し引くと、前の回に用意された作業の分が今の回の別の作業と
    /// 相殺し、「触れていない」に見える。
    noticed_progress: Vec<ProgressToken>,
    /// 問い合わせ自身が始める作業の題（`query progress`）。この題で始まった作業は、
    /// 尋ねている間に始まって終わっても答えを捨てる理由にしない。
    ///
    /// **動いている間は今までどおり待つ**（[`Self::running_progress`] には入れる）。
    query_progress_titles: &'static [&'static str],
    /// hover の応答で、綴りを探すコードフェンスの試す順。
    hover_fences: &'static [usize],
    /// 落ち着いた答えを求めて尋ね直す回数の上限。
    settled_attempts: usize,
    /// 要求 1 本の応答・始まった作業の終わりを待つ合計の上限。無ければ待ち続ける。
    ///
    /// **既定は無し。** 子プロセスを起動する側（[`super::Client`]）だけが渡す。バイト列で
    /// 組んだ往復は尽きれば終わるので、時間に触れずに確かめられる。
    streaming_limit: Option<Duration>,
}

impl<R: BufRead, W: Write> Connection<R, W> {
    /// 読み口と書き口から往復を組み立てる。
    pub(crate) fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            next_id: RequestId::first(),
            open_documents: BTreeSet::new(),
            prepared_progress: Vec::new(),
            running_progress: Vec::new(),
            noticed_progress: Vec::new(),
            query_progress_titles: &[],
            hover_fences: hover::LEADING_FENCE,
            settled_attempts: SETTLED_ATTEMPTS,
            streaming_limit: None,
        }
    }

    /// 要求 1 本の応答・始まった作業の終わりを待つ合計の上限を付ける。
    pub(super) fn with_streaming_limit(mut self, limit: Duration) -> Self {
        self.streaming_limit = Some(limit);
        self
    }

    /// hover の応答で、綴りを探すコードフェンスの試す順を付ける。
    ///
    /// **既定は先頭のフェンスだけ。** どのフェンスに綴りがあるかはサーバごとに決まるので、
    /// 子プロセスを起動する側（[`super::Client`]）がサーバの指定から渡す。
    pub(super) fn with_hover_fences(mut self, fences: &'static [usize]) -> Self {
        self.hover_fences = fences;
        self
    }

    /// 問い合わせ自身が始める作業の題を付ける。
    ///
    /// **既定は空**（どの題の作業に触れても答えを捨てる）。題はサーバごとに決まるので、
    /// 子プロセスを起動する側（[`super::Client`]）がサーバの指定から渡す。
    pub(super) fn with_query_progress_titles(mut self, titles: &'static [&'static str]) -> Self {
        self.query_progress_titles = titles;
        self
    }

    /// 落ち着いた答えを求めて尋ね直す回数の上限を付ける。既定は [`SETTLED_ATTEMPTS`]。
    pub(super) fn with_settled_attempts(mut self, attempts: usize) -> Self {
        self.settled_attempts = attempts;
        self
    }

    /// サーバと握手し、サーバができることを受け取る。
    ///
    /// `initialize` 要求 → 応答 → `initialized` 通知までで 1 つの握手。**分けて公開しない**のは、
    /// `initialized` を送らないままだとサーバが要求を受け付けず、しかも黙って待つため
    /// (rules/naming.md「`And` を含む名前を作らない」の「2 つをまとめて表す 1 つの概念名」)。
    ///
    /// `root` はサーバに見せるワークスペースの根。開くファイルがどのプロジェクトのものかを
    /// サーバが決める起点になる。
    ///
    /// **Why not（`workspaceFolders` で渡す）**: typescript-language-server は
    /// `rootUri` からしか根を取らない（`workspaceFolders` は根の決定に使っていない）。
    /// 渡すには capabilities での宣言も要るので、宣言しない側の判断とも衝突する。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答が `initialize` の結果として読めないとき、
    /// サーバが error を返したとき。
    pub(crate) fn handshake(
        &mut self,
        root: &WorkspaceRoot,
    ) -> Result<ServerCapabilities, ConnectionError> {
        // ここだけ [`lsp_types`] の型を通さずに組み立てる。**`rootUri` が非推奨として
        // 印されており**（`workspaceFolders` に置き換わった扱い）、型のまま書くと
        // `-D warnings` に触れる。抑制を足すのは rules/coding.md「禁止事項」で塞いである。
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
            // 宣言するのは下の 2 つだけ。宣言した機能に応じてサーバはこちらへ
            // 要求を投げてくるので、支えていない機能の要求を呼び込まない。ただし
            // `window/showMessageRequest` のように宣言に依らず届く要求はあり、
            // それは `answer` が断る。
            //
            // Why（進捗を宣言する）: **サーバは読み込みの途中でも要求に答える。**
            // typescript-language-server はプロジェクトを読み終える前の
            // `textDocument/references` に空の答えを返すので、宣言しないと
            // 「呼び出し元が無い」と「まだ読んでいない」を区別できない。
            //
            // Why（callHierarchy を宣言する）: このサーバは**こちらが宣言したときだけ**
            // `callHierarchyProvider` を広告する（hover / references は宣言に依らず広告する）。
            // 宣言しないと、呼び出し先に答えられるサーバを `NotSupported` と読む。
            //
            // Why（`dynamicRegistration` を偽にする）: 真にすると、サーバは登録のために
            // `client/registerCapability` を投げてくる。支えていない要求を呼び込まない。
            "capabilities": {
                "window": { "workDoneProgress": true },
                "textDocument": {
                    "callHierarchy": { "dynamicRegistration": false },
                    "hover": { "contentFormat": ["markdown"] },
                },
            },
            "rootUri": root.uri().as_str(),
        });

        let result = self.request(Initialize::METHOD, Some(params))?;
        let initialized: InitializeResult =
            serde_json::from_value(result).map_err(|cause| ConnectionError::MalformedResult {
                method: Initialize::METHOD.to_owned(),
                cause,
            })?;

        self.notify(Initialized::METHOD, Some(json!({})))?;

        Ok(initialized.capabilities)
    }

    /// サーバの background indexing が終わるまで待つ。
    ///
    /// **Why**: sourcekit-lsp は index を作り終える前の references / callHierarchy に空を返し、
    /// しかもその時点では `$/progress` がまだ始まっていない（6.4.2 で実測）。進捗に触れた答えを
    /// 捨てて尋ね直す形では、始まる前の空を落ち着いた答えとして採ってしまう。
    ///
    /// **Why not（最初の進捗の終わりを待つ）**: `Package.swift` の外では進捗が来ないので、
    /// 沈黙の上限まで待ってサーバを kill する。この要求はその場合すぐに答える。
    ///
    /// 待つ間も [`super::SILENCE_LIMIT`] / [`super::STREAMING_LIMIT`] が効く。フィクスチャ
    /// （2 ファイル）では待ちが約 3 秒・最長の沈黙が約 2 秒で、**大きなパッケージでは未実測**。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、サーバが error を返したとき。**この要求を持たない
    /// （`MethodNotFound` を返す）サーバは失敗にしない** — 待てないだけで、問い合わせは送れる。
    /// 待てなかった結果の空の references は [`ReferencesOutcome::NoAnswer`] になる
    /// （呼び出し元が本当に無いときと区別しない。空配列を受けたときの既存の扱い）。
    pub(crate) fn synchronize_index(&mut self) -> Result<(), ConnectionError> {
        match self.request(SYNCHRONIZE_METHOD, Some(json!({ "index": true }))) {
            Ok(_) => Ok(()),
            Err(ConnectionError::ServerFailure { failure, .. })
                if failure.code == METHOD_NOT_FOUND =>
            {
                Ok(())
            }
            Err(cause) => Err(cause),
        }
    }

    /// サーバを終わらせる。
    ///
    /// `shutdown` 要求 → 応答 → `exit` 通知までで 1 つの終了手順。`exit` だけを送ると
    /// サーバは終了コードで異常を報告する。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、サーバが error を返したとき。
    pub(crate) fn shutdown(&mut self) -> Result<(), ConnectionError> {
        // 応答の result は見ない。仕様上 null で、中身を持たないため。
        //
        // Why not（null であることを検証する）: 非 null を返すサーバを落とすと、
        // `exit` を送る前に抜けてしまう。**終わらせるはずの手順が、終わらせずに帰る。**
        // `handshake` が result を読むのは、そちらの中身が要るからで、ここには無い。
        self.request(Shutdown::METHOD, None)?;
        self.notify(Exit::METHOD, None)
    }

    /// 指定した版のファイルをサーバに開かせる。
    ///
    /// 既に開いているドキュメントには送らない。**候補ペアは同じファイルを何度も指す**
    /// （1 つのファイルに複数のチャンクがある）ので、素直に送ると同じ URI への `didOpen` が
    /// 重なる。LSP は既に開いているドキュメントへの `didOpen` の扱いを定めていない。
    ///
    /// # Errors
    ///
    /// パラメータを JSON にできないとき、送信が失敗したとき。
    pub(crate) fn open_document(
        &mut self,
        document: &SourceDocument,
    ) -> Result<(), ConnectionError> {
        if self.open_documents.contains(document.uri()) {
            return Ok(());
        }

        let params = DidOpenTextDocumentParams {
            text_document: document.to_text_document_item(),
        };
        let params = serde_json::to_value(params)
            .map_err(not_serializable_error_of(DidOpenTextDocument::METHOD))?;
        self.notify(DidOpenTextDocument::METHOD, Some(params))?;

        // 送れてから覚える。送れていないものを開いていることにすると、
        // 開いていないドキュメントへ `didClose` を送る。
        self.open_documents.insert(document.uri().clone());

        Ok(())
    }

    /// 開かせたファイルを閉じさせる。開いていなければ何もしない。
    ///
    /// # Errors
    ///
    /// パラメータを JSON にできないとき、送信が失敗したとき。
    pub(crate) fn close_document(
        &mut self,
        document: &SourceDocument,
    ) -> Result<(), ConnectionError> {
        if !self.open_documents.contains(document.uri()) {
            return Ok(());
        }

        let params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: document.uri().clone(),
            },
        };
        let params = serde_json::to_value(params)
            .map_err(not_serializable_error_of(DidCloseTextDocument::METHOD))?;
        self.notify(DidCloseTextDocument::METHOD, Some(params))?;

        self.open_documents.remove(document.uri());

        Ok(())
    }

    /// 開かせたファイルの、指定位置にある名前の型の綴りを尋ねる。
    ///
    /// `position` は `Chunk::name_position` が指す識別子の位置。答えが無かったのか
    /// 読めなかったのかは [`HoverOutcome`] が分けて持つ。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答を hover の結果として読めないとき。
    pub(crate) fn hover(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<HoverOutcome, ConnectionError> {
        // 開かせていないドキュメントへ送ると、サーバは中身を知らないまま null を返す。
        // 「その位置に型が無い」と「開かせ忘れ」が同じ答えになるので、送る前に断る。
        if !self.open_documents.contains(document.uri()) {
            return Err(ConnectionError::DocumentNotOpen {
                uri: document.uri().clone(),
            });
        }

        self.hovered(document.uri().clone(), position)
    }

    /// 宣言の場所を指して、そこにある名前の型の綴りを尋ねる。
    ///
    /// `site` は [`Connection::type_definition`] が返した場所。
    ///
    /// **宣言のあるファイルは、呼び出し側が先に開かせておく。** 開かせていないファイルへ
    /// 送ると、サーバは綴りを持たない応答を返す（[`HoverOutcome::Unreadable`] になる。
    /// typescript-language-server 6.0.0 で実測）。
    ///
    /// **Why not（[`Connection::hover`] と同じく開かせていなければ断る）**: 宣言の場所は
    /// サーバ自身が返した URI で、こちらは `SourceDocument` を持っていない。
    /// 断るために作らせると、**尋ねるだけの経路にファイルを読ませる**ことになる。
    ///
    /// # Errors
    ///
    /// パラメータを JSON にできないとき、送受信が失敗したとき、
    /// 応答を hover の結果として読めないとき。
    pub(crate) fn hover_at_declaration(
        &mut self,
        site: &DeclarationSite,
    ) -> Result<HoverOutcome, ConnectionError> {
        self.hovered(site.uri().clone(), site.position())
    }

    /// 指定した URI の指定位置へ hover を送り、応答を読む。
    ///
    /// 開かせてあるかの断りは呼び出し側が置く。**断る理由が呼び出し側で違う**ので、
    /// ここにまとめると片方に合わない断りが入る。
    ///
    /// 答えを採るのは**サーバの作業が動いていないとき**だけ。読み込みの前に尋ねると、
    /// サーバは推論された型に `any` を綴って返す（typescript-language-server 6.0.0 で実測）。
    /// `any` は型として読める綴りなので、そのまま採ると**中身の違う 2 つが
    /// 「単一化可能」に出る**（偽陽性）。
    ///
    /// # Errors
    ///
    /// パラメータを JSON にできないとき、送受信が失敗したとき、
    /// 応答を hover の結果として読めないとき。
    fn hovered(
        &mut self,
        uri: Uri,
        position: SourcePosition,
    ) -> Result<HoverOutcome, ConnectionError> {
        let params = HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: position.to_lsp_position(),
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let params = serde_json::to_value(params)
            .map_err(not_serializable_error_of(HoverRequest::METHOD))?;

        self.settled_outcome_of(
            params,
            Self::ask_hover_once,
            HoverOutcome::ServerStillWorking,
        )
    }

    /// hover を 1 往復だけ尋ねる。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答を hover の結果として読めないとき。
    fn ask_hover_once(&mut self, params: Value) -> Result<HoverOutcome, ConnectionError> {
        let result = self.request(HoverRequest::METHOD, Some(params))?;
        // 答えが無いときサーバは null を返す。`Option` で受けて、応答が読めなかった
        // 場合と分ける。
        let answered: Option<Hover> =
            serde_json::from_value(result).map_err(|cause| ConnectionError::MalformedResult {
                method: HoverRequest::METHOD.to_owned(),
                cause,
            })?;

        Ok(match answered.as_ref() {
            Some(hover) => hover::outcome_of_answer(hover, self.hover_fences),
            None => HoverOutcome::NoAnswer,
        })
    }

    /// 開かせたファイルの、指定位置に書かれた型が宣言されている場所を尋ねる。
    ///
    /// `position` は `TypeReference::position` が指す型名の位置。宣言が無かったのか
    /// 読めなかったのかは [`DeclarationSiteOutcome`] が分けて持つ。
    ///
    /// **TypeScript では `textDocument/definition` では届かない。** 輸入した型名に送ると
    /// `import Amount` を宣言している import 文の綴りが返り、そこからもう一度尋ねても
    /// 同じ場所へ戻る（typescript-language-server 6.0.0 で実測）。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答を typeDefinition の結果として読めないとき。
    pub(crate) fn type_definition(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<DeclarationSiteOutcome, ConnectionError> {
        let params = self.declaration_params_of(GotoTypeDefinition::METHOD, document, position)?;

        // **落ち着きを待たない。** typeDefinition を尋ねるのは TypeScript だけで、読み込みの
        // 途中に空が返る例を測っていない。途中の空を採っても「宣言の場所を答えない」（測れない）に
        // 倒れるだけで、偽の答えにはならない。
        Ok(
            match self
                .ask_declaration_sites_once(GotoTypeDefinition::METHOD, params)?
                .as_ref()
            {
                Some(answered) => declaration_site::outcome_of(answered),
                None => DeclarationSiteOutcome::NoAnswer,
            },
        )
    }

    /// 開かせたファイルの、指定位置に書かれた名前が宣言されている場所を尋ねる。
    ///
    /// `position` は `TypeReference::position` が指す型名の位置。
    ///
    /// **rust-analyzer では typeDefinition ではなくこちらを使う。** typeDefinition は
    /// 名前ではなく**その名前が指す型**の宣言を返すので、型エイリアス（`type Amount = u64`）
    /// には空を、ジェネリックな型（`Option<User>`）には型引数の宣言まで並べて返す。
    /// definition は書かれた名前の宣言を 1 件返す（rust-analyzer 1.94.1 で実測）。
    ///
    /// 答えを採るのは**サーバの作業が動いていないとき**だけ（[`Self::settled_outcome_of`]）。
    /// 読み込みの途中に返った空を採ると、宣言のある名前が「宣言の場所を答えない」に倒れる。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答を definition の結果として読めないとき。
    pub(crate) fn definition(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<DeclarationSiteOutcome, ConnectionError> {
        Ok(
            match self.settled_declaration_sites_of(
                SettledDeclarationQuery::Definition,
                document,
                position,
            )? {
                SettledDeclarationSites::Answered(Some(answered)) => {
                    declaration_site::outcome_of(&answered)
                }
                SettledDeclarationSites::Answered(None) => DeclarationSiteOutcome::NoAnswer,
                SettledDeclarationSites::ServerStillWorking => {
                    DeclarationSiteOutcome::ServerStillWorking
                }
            },
        )
    }

    /// 開かせたファイルの、指定位置に書かれた trait の impl を尋ねる。
    ///
    /// `position` は trait パスの末尾の名前。rust-analyzer は impl ごとに**対象型の範囲**を
    /// 返す（2026-09-21 版で実測）。モジュール名（`other::Far` の `other`）には空を返す。
    ///
    /// 答えを採るのは [`Self::definition`] と同じく、サーバの作業が動いていないときだけ。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答を implementation の結果として読めないとき。
    pub(crate) fn implementation(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<ImplementationOutcome, ConnectionError> {
        Ok(
            match self.settled_declaration_sites_of(
                SettledDeclarationQuery::Implementation,
                document,
                position,
            )? {
                SettledDeclarationSites::Answered(Some(answered)) => {
                    declaration_site::implementation_outcome_of(&answered)
                }
                SettledDeclarationSites::Answered(None) => ImplementationOutcome::NoAnswer,
                SettledDeclarationSites::ServerStillWorking => {
                    ImplementationOutcome::ServerStillWorking
                }
            },
        )
    }

    /// 複数の候補が返ったときに先頭を選ばない definition。
    ///
    /// 答えを採るのは [`Self::definition`] と同じく、サーバの作業が動いていないときだけ。
    ///
    /// # Errors
    ///
    /// definition の往復、応答の解釈に失敗したとき。
    pub(crate) fn unique_definition(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<declaration_site::UniqueDeclarationSiteOutcome, ConnectionError> {
        Ok(
            match self.settled_declaration_sites_of(
                SettledDeclarationQuery::Definition,
                document,
                position,
            )? {
                SettledDeclarationSites::Answered(Some(answered)) => {
                    declaration_site::unique_outcome_of(&answered)
                }
                SettledDeclarationSites::Answered(None) => {
                    declaration_site::UniqueDeclarationSiteOutcome::Unambiguous(
                        DeclarationSiteOutcome::NoAnswer,
                    )
                }
                SettledDeclarationSites::ServerStillWorking => {
                    declaration_site::UniqueDeclarationSiteOutcome::Unambiguous(
                        DeclarationSiteOutcome::ServerStillWorking,
                    )
                }
            },
        )
    }

    /// 宣言の場所を返す問い合わせを、作業に触れていない答えが返るまで尋ね直す。
    ///
    /// **2 つは要求も応答も同じ形**で、違うのはメソッドの名前だけ。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答をその問い合わせの結果として読めないとき。
    fn settled_declaration_sites_of(
        &mut self,
        query: SettledDeclarationQuery,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<SettledDeclarationSites, ConnectionError> {
        let (method, ask_once): (_, fn(&mut Self, Value) -> _) = match query {
            SettledDeclarationQuery::Definition => {
                (GotoDefinition::METHOD, Self::ask_definition_once)
            }
            SettledDeclarationQuery::Implementation => {
                (GotoImplementation::METHOD, Self::ask_implementation_once)
            }
        };
        let params = self.declaration_params_of(method, document, position)?;

        self.settled_outcome_of(
            params,
            ask_once,
            SettledDeclarationSites::ServerStillWorking,
        )
    }

    /// definition を 1 往復だけ尋ねる。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答を definition の結果として読めないとき。
    fn ask_definition_once(
        &mut self,
        params: Value,
    ) -> Result<SettledDeclarationSites, ConnectionError> {
        self.ask_declaration_sites_once(GotoDefinition::METHOD, params)
            .map(SettledDeclarationSites::Answered)
    }

    /// implementation を 1 往復だけ尋ねる。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答を implementation の結果として読めないとき。
    fn ask_implementation_once(
        &mut self,
        params: Value,
    ) -> Result<SettledDeclarationSites, ConnectionError> {
        self.ask_declaration_sites_once(GotoImplementation::METHOD, params)
            .map(SettledDeclarationSites::Answered)
    }

    /// 宣言の場所を返す問い合わせのパラメータ。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき。
    fn declaration_params_of(
        &self,
        method: &'static str,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<Value, ConnectionError> {
        // 開かせていないドキュメントへ送ると、サーバは中身を知らないまま null を返す。
        // 「宣言が無い」と「開かせ忘れ」が同じ答えになるので、送る前に断る。
        if !self.open_documents.contains(document.uri()) {
            return Err(ConnectionError::DocumentNotOpen {
                uri: document.uri().clone(),
            });
        }

        let params = GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: document.uri().clone(),
                },
                position: position.to_lsp_position(),
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        serde_json::to_value(params).map_err(not_serializable_error_of(method))
    }

    /// 宣言の場所を返す問い合わせを 1 往復だけ尋ねる。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答をその問い合わせの結果として読めないとき。
    fn ask_declaration_sites_once(
        &mut self,
        method: &'static str,
        params: Value,
    ) -> Result<Option<GotoDefinitionResponse>, ConnectionError> {
        let result = self.request(method, Some(params))?;
        // 宣言が無いときサーバは null を返す。`Option` で受けて、応答が読めなかった
        // 場合と分ける。
        let answered: Option<GotoDefinitionResponse> =
            serde_json::from_value(result).map_err(|cause| ConnectionError::MalformedResult {
                method: method.to_owned(),
                cause,
            })?;

        Ok(answered)
    }

    /// 開かせたファイルの、指定位置にある名前を参照しているところを尋ねる。
    ///
    /// `position` は `Chunk::name_position` が指す識別子の位置。返るのは参照元の
    /// ファイルで、読めなかったのか 1 件も無かったのかは [`ReferencesOutcome`] が分けて持つ。
    ///
    /// **宣言そのものは数えない**（`include_declaration` を立てない）。数えると、
    /// 呼び出し元が 1 件も無いチャンクでも自分の宣言だけが返り、**自分のドメインに
    /// 呼ばれている**ように読める。
    ///
    /// 答えを採るのは**サーバの作業が動いていないとき**だけ。動いている間の答えは
    /// まだ見ていないファイルの分が抜けており、それを最終的なシグナルとして扱うと、
    /// 呼び出し元の分布が実際より狭く出る。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答を references の結果として読めないとき。
    pub(crate) fn references(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<ReferencesOutcome, ConnectionError> {
        // 開かせていないドキュメントへ送ると、サーバは中身を知らないまま空を返す。
        // 「参照元が無い」と「開かせ忘れ」が同じ答えになるので、送る前に断る。
        if !self.open_documents.contains(document.uri()) {
            return Err(ConnectionError::DocumentNotOpen {
                uri: document.uri().clone(),
            });
        }

        let params = ReferenceParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: document.uri().clone(),
                },
                position: position.to_lsp_position(),
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: ReferenceContext {
                include_declaration: false,
            },
        };
        let params =
            serde_json::to_value(params).map_err(not_serializable_error_of(References::METHOD))?;

        self.settled_outcome_of(
            params,
            Self::ask_references_once,
            ReferencesOutcome::ServerStillWorking,
        )
    }

    /// 開かせたファイルの、指定位置にある名前が呼んでいる相手を尋ねる。
    ///
    /// `position` は `Chunk::name_position` が指す識別子の位置。返るのは呼び出し先の
    /// ファイルで、読めなかったのか 1 件も無かったのかは [`CalleesOutcome`] が分けて持つ。
    ///
    /// **1 往復では済まない。** `textDocument/prepareCallHierarchy` で起点を取り、
    /// それを `callHierarchy/outgoingCalls` へ渡す。2 つ合わせて 1 回の問い合わせとして
    /// 落ち着きを見る（[`Self::ask_callees_once`]）。
    ///
    /// 答えを採るのは**サーバの作業が動いていないとき**だけ。動いている間の答えは
    /// まだ見ていないファイルの分が抜けており、それを最終的なシグナルとして扱うと、
    /// 依存先の広がりが実際より狭く出る。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、パラメータを JSON にできないとき、
    /// 送受信が失敗したとき、応答を callHierarchy の結果として読めないとき。
    pub(crate) fn callees(
        &mut self,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<CalleesOutcome, ConnectionError> {
        // 開かせていないドキュメントへ送ると、サーバは中身を知らないまま起点を返さない。
        // 「起点が無い」と「開かせ忘れ」が同じ答えになるので、送る前に断る。
        if !self.open_documents.contains(document.uri()) {
            return Err(ConnectionError::DocumentNotOpen {
                uri: document.uri().clone(),
            });
        }

        let params = CallHierarchyPrepareParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: document.uri().clone(),
                },
                position: position.to_lsp_position(),
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let params = serde_json::to_value(params)
            .map_err(not_serializable_error_of(CallHierarchyPrepare::METHOD))?;

        self.settled_outcome_of(
            params,
            Self::ask_callees_once,
            CalleesOutcome::ServerStillWorking,
        )
    }

    /// そのファイルを、サーバがどのプロジェクトの一員として扱っているかを尋ねる。
    ///
    /// 先に [`Connection::open_document`] で開かせておく。開かせる前は、サーバが
    /// まだそのファイルにプロジェクトを割り当てていない。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、送受信が失敗したとき、
    /// 応答からプロジェクトの綴りを読めないとき。
    pub(crate) fn project_membership(
        &mut self,
        document: &SourceDocument,
    ) -> Result<ProjectMembershipOutcome, ConnectionError> {
        if !self.open_documents.contains(document.uri()) {
            return Err(ConnectionError::DocumentNotOpen {
                uri: document.uri().clone(),
            });
        }

        // tsserver は URI ではなくパスで受け取る。**URI から戻さず**、開かせるときに
        // 使った絶対パスをそのまま渡す（戻す道は Windows のドライブ文字で必ず落ちる）。
        //
        // `json!` は値を JSON にできないと panic するが、`SourceDocument` を作れた時点で
        // このパスは UTF-8（`uri::file_uri_of` が読めない要素を弾いている）。
        let path = document.path();

        let params = json!({
            "command": TSSERVER_REQUEST_COMMAND,
            "arguments": [
                PROJECT_INFO_COMMAND,
                { "file": path, "needFileNameList": false },
            ],
        });
        let result = self.request(ExecuteCommand::METHOD, Some(params))?;

        let Some(project) = project_membership::project_of(&result) else {
            return Err(ConnectionError::UnreadableProject { result });
        };

        Ok(project_membership::membership_of(&project))
    }

    /// サーバの作業に触れていない答えが返るまで、上限まで尋ね直す。
    ///
    /// `ask_once` はその問い合わせを 1 往復だけ送るもの、`still_working` は上限まで
    /// 落ち着かなかったときの答え。**問い合わせの種類で分けない。** 読み込み中の答えが
    /// 実際と違うのは references も hover も同じで、分けて持つと**同じ「落ち着き」の判定が
    /// 2 つ別々に育つ**（片方だけが直る形になる）。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答をその問い合わせの結果として読めないとき。
    fn settled_outcome_of<T>(
        &mut self,
        params: Value,
        ask_once: fn(&mut Self, Value) -> Result<T, ConnectionError>,
        still_working: T,
    ) -> Result<T, ConnectionError> {
        let settled = self.outcome_untouched_by_work_of(params, ask_once, still_working);

        // 用意されただけの作業を覚えておくのは、**この問い合わせの間だけ**。持ち越すと、
        // 始まらないまま捨てられた token 1 つで、以降の問い合わせがすべて
        // 落ち着かなかったことになる。
        self.prepared_progress.clear();

        settled
    }

    /// 作業に触れていない答えを、上限まで尋ね直して探す。
    ///
    /// 上限まで落ち着かなければ `still_working` を返す。知らされた作業（`noticed_progress`）は
    /// 尋ねる前に毎回ここで空にし、用意された作業を忘れるのは呼び出し元
    /// （[`Self::settled_outcome_of`]）の担当。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答をその問い合わせの結果として読めないとき。
    fn outcome_untouched_by_work_of<T>(
        &mut self,
        params: Value,
        ask_once: fn(&mut Self, Value) -> Result<T, ConnectionError>,
        still_working: T,
    ) -> Result<T, ConnectionError> {
        // 読み込み中に返ってきた答えは、**サーバがまだ見ていないファイルの分が抜けている**
        // （references なら呼び出し元が欠け、hover なら推論された型が `any` になる）。
        // 作業が終わってから尋ね直し、**作業に触れていない答えだけを採る**。
        let mut attempts_left = self.settled_attempts;

        while attempts_left > 0 {
            // **尋ねる前に、動いている作業を待ち切る。** 動いている最中に送ると、
            // その作業が終わってから応答が届いたときに、こちらからは何も起きなかったように
            // 見える（前の問い合わせで覚えた作業なので、今の回には覚えない）。
            self.wait_for_running_progress()?;

            self.noticed_progress.clear();
            let answered = match ask_once(self, params.clone()) {
                Ok(answered) => Some(answered),
                Err(ConnectionError::ServerFailure { failure, .. })
                    if failure.code == CONTENT_MODIFIED =>
                {
                    None
                }
                Err(cause) => return Err(cause),
            };

            // 「今動いているか」だけでは足りない。**尋ねている間に始まって終わった作業**が
            // あると、読み込み前に計算された答えを受け取りながら、手元では何も動いて
            // いないように見える（実測: 進捗の終わりが応答より先に届き、答えは 0 件）。
            let noticed_while_answering = !self.noticed_progress.is_empty();
            // 用意されただけの作業も落ち着いていない扱いにする。始まりの通知が応答より
            // 後ろに並ぶと、こちらからは何も起きていないように見える。
            let work_is_pending =
                !self.running_progress.is_empty() || !self.prepared_progress.is_empty();
            let untouched_by_work = !noticed_while_answering && !work_is_pending;
            if untouched_by_work {
                if let Some(answered) = answered {
                    return Ok(answered);
                }
            }

            attempts_left -= 1;
        }

        Ok(still_working)
    }

    /// references を 1 往復だけ尋ねる。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、応答を references の結果として読めないとき。
    fn ask_references_once(&mut self, params: Value) -> Result<ReferencesOutcome, ConnectionError> {
        let result = self.request(References::METHOD, Some(params))?;
        // 参照元が無いときサーバは null を返す。`Option` で受けて、応答が読めなかった
        // 場合と分ける。
        let answered: Option<Vec<Location>> =
            serde_json::from_value(result).map_err(|cause| ConnectionError::MalformedResult {
                method: References::METHOD.to_owned(),
                cause,
            })?;

        Ok(match answered.as_deref() {
            Some(locations) => references::outcome_of(locations),
            None => ReferencesOutcome::NoAnswer,
        })
    }

    /// 呼び出し先を 1 回だけ尋ねる（prepare → outgoingCalls の 2 往復で 1 回）。
    ///
    /// `params` は `prepareCallHierarchy` のもの。**起点は毎回取り直す。**
    /// 尋ね直すのはサーバが作業していたときで、作業の前に取った起点は
    /// そのとき見えていた宣言を指しているため（[`Self::outcome_untouched_by_work_of`]）。
    ///
    /// # Errors
    ///
    /// パラメータを JSON にできないとき、送受信が失敗したとき、
    /// 応答を callHierarchy の結果として読めないとき。
    fn ask_callees_once(&mut self, params: Value) -> Result<CalleesOutcome, ConnectionError> {
        let result = self.request(CallHierarchyPrepare::METHOD, Some(params))?;
        // 起点が無いときサーバは null を返す。空配列と同じ扱いにしてよい
        // （どちらも「その位置に起点が無い」で、[`call_hierarchy::start_of`] が畳む）。
        let prepared: Option<Vec<CallHierarchyItem>> =
            serde_json::from_value(result).map_err(|cause| ConnectionError::MalformedResult {
                method: CallHierarchyPrepare::METHOD.to_owned(),
                cause,
            })?;
        let prepared = prepared.unwrap_or_default();

        let item = match call_hierarchy::start_of(&prepared) {
            CallHierarchyStart::Item(item) => item,
            CallHierarchyStart::Undecidable(outcome) => return Ok(outcome),
        };

        let params = CallHierarchyOutgoingCallsParams {
            item: item.clone(),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let params = serde_json::to_value(params).map_err(not_serializable_error_of(
            CallHierarchyOutgoingCalls::METHOD,
        ))?;

        let result = self.request(CallHierarchyOutgoingCalls::METHOD, Some(params))?;
        // 呼び出し先が無いときサーバは null を返す。`Option` で受けて、応答が読めなかった
        // 場合と分ける。
        let answered: Option<Vec<CallHierarchyOutgoingCall>> = serde_json::from_value(result)
            .map_err(|cause| ConnectionError::MalformedResult {
                method: CallHierarchyOutgoingCalls::METHOD.to_owned(),
                cause,
            })?;

        Ok(match answered.as_deref() {
            Some(calls) => call_hierarchy::outcome_of(calls),
            None => CalleesOutcome::NoCallees,
        })
    }

    /// サーバが始めた作業がすべて終わるまで、届くメッセージを読み進める。
    ///
    /// 待つのは**始まったと分かっている作業だけ**。始まっていないものを待つと、
    /// 何も送ってこないサーバの前で、沈黙の上限まで待たされる。
    ///
    /// # Errors
    ///
    /// 読み取りが失敗したとき、要求していない応答が届いたとき、
    /// 終わりを待つ合計の上限を超えたとき。
    fn wait_for_running_progress(&mut self) -> Result<(), ConnectionError> {
        let started = Instant::now();

        while !self.running_progress.is_empty() {
            if let Some(responded) =
                self.handled_message_within(started, || Awaited::RunningProgress)?
            {
                return Err(ConnectionError::UnrequestedResponse {
                    received: responded.0,
                });
            }

            // 待っていた終わりを捌いた直後に確かめると、間に合った作業まで期限で落とす。
            if self.running_progress.is_empty() {
                break;
            }

            self.check_streaming_limit(started, || Awaited::RunningProgress)?;
        }

        Ok(())
    }

    /// 要求を送り、その応答の result を待つ。
    ///
    /// # Errors
    ///
    /// 送受信が失敗したとき、待っている id と違う応答が届いたとき、
    /// サーバが error を返したとき。
    fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value, ConnectionError> {
        let id = self.next_id;
        self.next_id = id.next();

        self.send(&message::request_payload_of(id, method, params))?;
        self.response_of(id, method)
    }

    /// 通知を送る。応答は待たない。
    ///
    /// # Errors
    ///
    /// 送信が失敗したとき。
    fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), ConnectionError> {
        self.send(&message::notification_payload_of(method, params))
    }

    /// `id` の応答が届くまで読み、その result を返す。
    ///
    /// `method` は失敗を報告するときに、どの要求が落ちたのかを出すために持つ。
    ///
    /// # Errors
    ///
    /// 読み取りが失敗したとき、待っている id と違う応答が届いたとき、
    /// サーバが error を返したとき、応答を待つ合計の上限を超えたとき。
    fn response_of(&mut self, id: RequestId, method: &str) -> Result<Value, ConnectionError> {
        let started = Instant::now();
        let awaited = || Awaited::Response {
            method: method.to_owned(),
        };

        loop {
            let Some((responded, outcome)) = self.handled_message_within(started, awaited)? else {
                self.check_streaming_limit(started, awaited)?;
                continue;
            };

            if responded != id {
                return Err(ConnectionError::UnexpectedResponse {
                    expected: id,
                    received: responded,
                });
            }

            return match outcome {
                ResponseOutcome::Success(result) => Ok(result),
                ResponseOutcome::Failure(failure) => Err(ConnectionError::ServerFailure {
                    method: method.to_owned(),
                    failure,
                }),
            };
        }
    }

    /// `started` から数えて、待つ合計の上限を超えていれば失敗させる。
    ///
    /// **待っているものでない 1 通を捌いた後にだけ呼ぶ。** 何も届かない形は読み口の
    /// 沈黙の上限が受け持つ。最初に届いた応答まで落とすと、期限の長さに関わらず
    /// 速いサーバを殺す。1 通の途中で待つ形は [`Self::handled_message_within`] が受け持つ。
    ///
    /// # Errors
    ///
    /// 上限を超えていたとき。`awaited` は何を待っていたかを、超えたときにだけ組み立てる
    /// （通知 1 通ごとに呼ばれるので、超えていないうちは作らない）。
    fn check_streaming_limit(
        &self,
        started: Instant,
        awaited: impl FnOnce() -> Awaited,
    ) -> Result<(), ConnectionError> {
        let Some(limit) = self.streaming_limit else {
            return Ok(());
        };

        if started.elapsed() < limit {
            return Ok(());
        }

        Err(ConnectionError::StreamingLimitExceeded {
            awaited: awaited(),
            waited: limit,
            streamed: Streamed::OtherMessages,
        })
    }

    /// 次の 1 通を、`started` から数えた待つ合計の上限までに読み終わる形で読み、
    /// 応答でなければその場で捌く。
    ///
    /// **1 通の途中でも期限を見る。** 1 フレームを少しずつ送り続けるサーバの前では、
    /// 1 通を捌いた後の確認（[`Self::check_streaming_limit`]）まで届かない。
    ///
    /// そのぶん、待っている応答・作業の終わりのフレームでも、上限を過ぎた後に読み口から補充すれば
    /// 落とす（フレームの種類は、読み終わるまで分からない）。上限は実測より桁違いに広いので、
    /// 速いサーバを殺さないという [`Self::check_streaming_limit`] の考え方とはぶつからない。
    ///
    /// # Errors
    ///
    /// [`Self::handled_message`] と同じ場合。フレームを読み終わる前に上限を過ぎたときは、
    /// 読み取りの失敗ではなく上限を超えたこととして返す。
    fn handled_message_within(
        &mut self,
        started: Instant,
        awaited: impl FnOnce() -> Awaited,
    ) -> Result<Option<(RequestId, ResponseOutcome)>, ConnectionError> {
        let Some(limit) = self.streaming_limit else {
            return self.handled_message(None);
        };

        match self.handled_message(started.checked_add(limit)) {
            Err(ConnectionError::Framing(FramingError::UnfinishedByDeadline)) => {
                Err(ConnectionError::StreamingLimitExceeded {
                    awaited: awaited(),
                    waited: limit,
                    streamed: Streamed::UnfinishedFrame,
                })
            }
            handled => handled,
        }
    }

    /// 次の 1 通を読み、応答でなければその場で捌く。
    ///
    /// 応答だったときだけ、その id と中身を返す。
    ///
    /// # Errors
    ///
    /// 読み取りが失敗したとき（`deadline` までに読み終わらないときを含む）、中身を解釈できないとき、
    /// 要求への返信を書き出せないとき。
    fn handled_message(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<Option<(RequestId, ResponseOutcome)>, ConnectionError> {
        let payload =
            framing::payload_of(&mut self.reader, deadline).map_err(ConnectionError::Framing)?;
        let message = ServerMessage::from_payload(&payload).map_err(ConnectionError::Message)?;

        match message {
            // 応答の前後にサーバの通知（window/logMessage・$/progress）が挟まる。
            // 通知に応答は要らないが、進捗の終わりだけは覚える。
            ServerMessage::Notification { method, params } => {
                self.note_progress(&method, params.as_ref())?;
                Ok(None)
            }
            // 要求には返す。黙って捨てると、応答を待つサーバはそこで止まり、
            // こちらは次のフレームを待つので、双方が待ち合う。
            ServerMessage::Request { id, method, params } => {
                self.answer(&id, &method, params.as_ref())?;
                Ok(None)
            }
            ServerMessage::Response { id, outcome } => Ok(Some((id, outcome))),
        }
    }

    /// サーバからの要求に返す。
    ///
    /// 進捗を作ってよいかの要求だけは受ける（受けないと進捗が届かない）。
    /// **それ以外は支えていないと返す。**
    ///
    /// 受けた時点では**待つ対象にしない**。この要求は token を用意するだけで、
    /// 作業が始まったことを意味しない。始まらないまま捨てられた token を待つと、
    /// 終わりの来ない作業を待ち続ける。始まりを覚えるのは [`Self::note_progress`]。
    ///
    /// # Errors
    ///
    /// 進捗の要求から token を読めないとき、書き出しが失敗したとき。
    fn answer(
        &mut self,
        id: &ServerRequestId,
        method: &str,
        params: Option<&Value>,
    ) -> Result<(), ConnectionError> {
        if method != WorkDoneProgressCreate::METHOD {
            return self.send(&message::method_not_found_payload_of(id, method));
        }

        let created: WorkDoneProgressCreateParams = serde_json::from_value(params_or_null(params))
            .map_err(malformed_params_error_of(WorkDoneProgressCreate::METHOD))?;

        self.send(&message::null_result_payload_of(id))?;

        // ここでも覚える。**作業が起きうると分かるのはこの時点**で、尋ねている間に
        // ここを通ったかどうかが、答えを信用してよいかの判断材料になる
        // （`running_progress` は始まって終わると空に戻り、痕跡が残らない）。
        self.noticed_progress.push(created.token.clone());
        self.prepared_progress.push(created.token);

        Ok(())
    }

    /// 動いている作業を、始まりと終わりの通知で覚える。進捗でない通知は見ない。
    ///
    /// **待つ対象にするのは始まりの通知から。** token を作ってよいかの要求
    /// （[`Self::answer`]）は用意するだけで、そのまま始まらないこともある。
    ///
    /// # Errors
    ///
    /// 進捗の通知から token と中身を読めないとき。
    fn note_progress(
        &mut self,
        method: &str,
        params: Option<&Value>,
    ) -> Result<(), ConnectionError> {
        if method != Progress::METHOD {
            return Ok(());
        }

        let progress: ProgressParams = serde_json::from_value(params_or_null(params))
            .map_err(malformed_params_error_of(Progress::METHOD))?;
        let ProgressParamsValue::WorkDone(work) = progress.value;

        match work {
            // **始まりでも覚える。** token を用意するのが前の問い合わせの最中で、
            // 始まりと終わりだけが次の問い合わせの最中に届く並びがある。用意した時点しか
            // 数えないと、その並びで「何も起きなかった」ように見える。
            WorkDoneProgress::Begin(begun) => {
                // 問い合わせ自身の作業なら、用意された時点で覚えた分も取り消す。
                // 取り消すのはその token だけなので、同じ回の別の作業は残る。
                if self.query_progress_titles.contains(&begun.title.as_str()) {
                    // 1 件だけ外す。同じ token を使い回されたとき、先に終わった別の作業の分まで
                    // 消すと、その作業に触れた答えを採ってしまう。
                    if let Some(index) = self
                        .noticed_progress
                        .iter()
                        .position(|token| *token == progress.token)
                    {
                        self.noticed_progress.remove(index);
                    }
                } else {
                    self.noticed_progress.push(progress.token.clone());
                }
                self.prepared_progress
                    .retain(|token| *token != progress.token);
                self.running_progress.push(progress.token);
            }
            WorkDoneProgress::End(_) => {
                self.prepared_progress
                    .retain(|token| *token != progress.token);
                self.running_progress
                    .retain(|token| *token != progress.token);
            }
            // 途中経過は動いていることを言い直しているだけで、待つ相手は変わらない。
            WorkDoneProgress::Report(_) => {}
        }

        Ok(())
    }

    /// payload を 1 フレームとして書き出す。
    ///
    /// # Errors
    ///
    /// 書き出しが失敗したとき。
    fn send(&mut self, payload: &Payload) -> Result<(), ConnectionError> {
        self.writer
            .write_all(&framing::framed_bytes_of(payload))
            .map_err(ConnectionError::Send)?;

        // 都度流す。パイプの向こうは応答を返すまでこちらの続きを読まないので、
        // 溜めたままだと双方が待ち合う。
        self.writer.flush().map_err(ConnectionError::Send)
    }
}

/// サーバが添えた値。付いていなければ `null`。
///
/// **付いていないことを別扱いにしない。** 読む相手（進捗）はどれも値を要求するので、
/// 無いのと読めないのは同じ「読めません」に落ちる。
fn params_or_null(params: Option<&Value>) -> Value {
    params.cloned().unwrap_or(Value::Null)
}

/// サーバが添えた値を読めなかったときの理由を、そのメソッド名で組み立てる。
fn malformed_params_error_of(
    method: &'static str,
) -> impl Fn(serde_json::Error) -> ConnectionError {
    move |cause| ConnectionError::MalformedParams {
        method: method.to_owned(),
        cause,
    }
}

/// パラメータを JSON にできなかったときの理由を、そのメソッド名で組み立てる。
fn not_serializable_error_of(
    method: &'static str,
) -> impl Fn(serde_json::Error) -> ConnectionError {
    move |cause| ConnectionError::ParamsNotSerializable {
        method: method.to_owned(),
        cause,
    }
}

/// 待つ合計の上限を超えたときに、待っていたもの。
///
/// **Why not（要求のメソッド名の文字列 1 つで持つ）**: 作業の終わりは要求ではなく通知で
/// 知らされるので、メソッド名の欄に `$/progress` を入れると、名前と実体が食い違う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Awaited {
    /// こちらが送った要求への応答。
    Response {
        /// 待っていた要求のメソッド名。
        method: String,
    },
    /// サーバが始めた作業の終わり。
    RunningProgress,
}

/// 待つ合計の上限を超えるまで、届き続けていたもの。
///
/// **Why not（別のバリアントに分ける）**: 期限も、超えたサーバを kill して後続を断る扱いも同じで、
/// 違うのは利用者に出す文だけ。バリアントを割ると、後続を断る経路が 2 つになる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Streamed {
    /// 応答以外のもの（通知・サーバの要求）。
    OtherMessages,
    /// 1 フレームの続き。少しずつ届き続け、読み終わらなかった。
    UnfinishedFrame,
}

impl fmt::Display for Awaited {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Response { method } => write!(formatter, "{method} の応答"),
            Self::RunningProgress => write!(formatter, "作業の終わり"),
        }
    }
}

/// 往復が失敗した理由。
#[derive(Debug)]
pub enum ConnectionError {
    /// フレームを読めなかった。
    Framing(FramingError),
    /// フレームの中身を解釈できなかった。
    Message(MessageError),
    /// 書き出せなかった。
    Send(io::Error),
    /// 待っている id と違う応答が届いた。
    UnexpectedResponse {
        /// 待っていた id。
        expected: RequestId,
        /// 届いた応答の id。
        received: RequestId,
    },
    /// サーバが error を返した。
    ServerFailure {
        /// 失敗した要求のメソッド名。
        method: String,
        /// サーバが返した内容。
        failure: ResponseFailure,
    },
    /// 応答以外のもの・1 フレームの続きが届き続け、待っている応答・作業の終わりが合計の
    /// 上限までに届かなかった。待っていたものと届き続けたものは
    /// [`super::ClientError::ServerKeptStreaming`] まで運ぶ。
    ///
    /// **沈黙の上限と分ける。** 何かは届き続けているので、「何も送ってこない」とは違う。
    StreamingLimitExceeded {
        /// 待っていたもの。サーバのログで何を繰り返していたかを読む手掛かりになる。
        awaited: Awaited,
        /// 待った合計の長さ。
        waited: Duration,
        /// 届き続けていたもの。
        streamed: Streamed,
    },
    /// 要求していない応答が届いた。
    ///
    /// 進捗の終わりを待っている間はこちらの要求が 1 つも出ていないので、
    /// 応答が来ること自体が食い違いになる。
    UnrequestedResponse {
        /// 届いた応答の id。
        received: RequestId,
    },
    /// サーバが添えた値を、そのメソッドのパラメータとして読めない。
    MalformedParams {
        /// 読めなかった要求・通知のメソッド名。
        method: String,
        /// 読めなかった理由。
        cause: serde_json::Error,
    },
    /// 応答の result を、そのメソッドの結果として読めない。
    MalformedResult {
        /// 読めなかった応答のメソッド名。
        method: String,
        /// 読めなかった理由。
        cause: serde_json::Error,
    },
    /// 送るパラメータを JSON にできない。
    ParamsNotSerializable {
        /// 送ろうとした要求のメソッド名。
        method: String,
        /// できなかった理由。
        cause: serde_json::Error,
    },
    /// 開かせていないドキュメントの位置を問い合わせようとした。
    ///
    /// サーバは知らない URI に対して null を返すので、送ってしまうと
    /// 「その位置に型が無い」と区別が付かない。
    DocumentNotOpen {
        /// 開かせていなかったドキュメントの URI。
        uri: Uri,
    },
    /// projectInfo の応答から、割り当てられたプロジェクトの綴りを読めない。
    ///
    /// **`MalformedResult` と分ける。** あちらは JSON として型に落とせなかった話で、
    /// こちらは**形は読めたが、こちらが見る項目が無かった**話。
    UnreadableProject {
        /// 読めなかった応答そのもの。項目の綴りが変わったのかを見分けるのに要る。
        result: Value,
    },
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Framing(cause) => write!(formatter, "{cause}"),
            Self::Message(cause) => write!(formatter, "{cause}"),
            Self::Send(cause) => write!(formatter, "LSP サーバへ送れません: {cause}"),
            Self::UnexpectedResponse { expected, received } => write!(
                formatter,
                "LSP サーバの応答の id が違います (待っていた id: {expected} / 届いた id: {received})"
            ),
            Self::ServerFailure { method, failure } => {
                write!(formatter, "LSP サーバが {method} を拒みました: {failure}")
            }
            Self::StreamingLimitExceeded {
                awaited,
                waited,
                streamed: Streamed::OtherMessages,
            } => write!(
                formatter,
                "LSP サーバの {awaited} を {} 秒待ちましたが、応答以外のものだけが届き続けて終わりませんでした",
                waited.as_secs_f64()
            ),
            Self::StreamingLimitExceeded {
                awaited,
                waited,
                streamed: Streamed::UnfinishedFrame,
            } => write!(
                formatter,
                "LSP サーバの {awaited} を {} 秒待ちましたが、1 通のフレームが少しずつ届き続けて読み終わりませんでした",
                waited.as_secs_f64()
            ),
            Self::UnrequestedResponse { received } => {
                write!(formatter, "要求していない応答が届きました (id {received})")
            }
            Self::MalformedParams { method, cause } => {
                write!(formatter, "{method} に添えられた値を読めません: {cause}")
            }
            Self::MalformedResult { method, cause } => write!(
                formatter,
                "LSP サーバの {method} の応答を読めません: {cause}"
            ),
            Self::ParamsNotSerializable { method, cause } => write!(
                formatter,
                "{method} のパラメータを JSON にできません: {cause}"
            ),
            Self::DocumentNotOpen { uri } => write!(
                formatter,
                "LSP サーバに開かせていないドキュメントです: {}",
                uri.as_str()
            ),
            Self::UnreadableProject { result } => write!(
                formatter,
                "LSP サーバの {} の応答に、割り当てられたプロジェクトがありません: {result}",
                ExecuteCommand::METHOD
            ),
        }
    }
}

impl Error for ConnectionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::UnexpectedResponse { .. }
            | Self::StreamingLimitExceeded { .. }
            | Self::UnrequestedResponse { .. }
            | Self::ServerFailure { .. }
            | Self::DocumentNotOpen { .. }
            | Self::UnreadableProject { .. } => None,
            Self::Framing(cause) => Some(cause),
            Self::Message(cause) => Some(cause),
            Self::Send(cause) => Some(cause),
            Self::MalformedResult { cause, .. }
            | Self::MalformedParams { cause, .. }
            | Self::ParamsNotSerializable { cause, .. } => Some(cause),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    use crate::test_support::{line, repository_path, signature_text};
    use lsp_types::HoverProviderCapability;

    /// テストが渡すワークスペースの根。実在するディレクトリからしか作れない。
    fn workspace_root() -> WorkspaceRoot {
        WorkspaceRoot::enclosing(&[repository_path("src/lib.rs")]).expect("根を決められる")
    }

    /// テストが開かせるドキュメント。実在するファイルからしか作れない。
    fn document_of(relative: &str, text: &str) -> SourceDocument {
        SourceDocument::new(&repository_path(relative), text.to_owned())
            .expect("ドキュメントにできる")
    }

    /// payload をフレームに並べたバイト列。サーバが吐く側として使う。
    fn frames_of(payloads: &[&str]) -> Vec<u8> {
        payloads
            .iter()
            .flat_map(|payload| framing::framed_bytes_of(&Payload::new((*payload).to_owned())))
            .collect()
    }

    /// 書き出されたフレームを順に解いたもの。
    fn sent_payloads(written: &[u8]) -> Vec<Value> {
        let mut reader = written;
        let mut payloads = Vec::new();

        while let Ok(payload) = framing::payload_of(&mut reader, None) {
            payloads.push(serde_json::from_str(payload.as_str()).expect("送った payload は JSON"));
        }

        payloads
    }

    /// 書き出されたフレームから method 名を順に取り出す。応答は method を持たないので飛ばす。
    fn sent_methods(written: &[u8]) -> Vec<String> {
        sent_payloads(written)
            .iter()
            .filter_map(|payload| payload["method"].as_str().map(str::to_owned))
            .collect()
    }

    /// 書き出されたフレームから id を順に取り出す。通知は id を持たないので飛ばす。
    fn sent_ids(written: &[u8]) -> Vec<u64> {
        sent_payloads(written)
            .iter()
            .filter_map(|payload| payload["id"].as_u64())
            .collect()
    }

    fn connection_over(server_output: &[u8]) -> Connection<&[u8], Vec<u8>> {
        Connection::new(server_output, Vec::new())
    }

    #[test]
    fn test_request_returns_the_result_of_the_matching_response() {
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#]);
        let mut connection = connection_over(&server_output);

        let result = connection
            .request("initialize", None)
            .expect("応答を受け取れる");

        assert_eq!(result, json!({"a": 1}));
    }

    #[test]
    fn test_request_skips_notifications_arriving_before_the_response() {
        // 通知を応答と取り違えていると、ここで id の突き合わせに失敗する
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":3}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        let result = connection
            .request("initialize", None)
            .expect("応答を受け取れる");

        assert_eq!(result, json!({"a": 1}));
    }

    #[test]
    fn test_request_skips_a_server_request_arriving_before_the_response() {
        // サーバからの要求は id を持つ。応答と取り違えると、待っている結果として拾う
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":9,"method":"client/registerCapability","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        let result = connection
            .request("initialize", None)
            .expect("応答を受け取れる");

        assert_eq!(result, json!({"a": 1}));
    }

    #[test]
    fn test_request_answers_a_server_request_before_taking_its_own_response() {
        // 返さないと、応答を待つサーバはそこで止まり、こちらは次のフレームを待つ
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":9,"method":"window/showMessageRequest","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        connection
            .request("initialize", None)
            .expect("応答を受け取れる");

        let sent = sent_payloads(&connection.writer);
        assert_eq!(sent.len(), 2, "要求 1 通と、サーバの要求への応答 1 通");
        assert_eq!(sent[1]["id"], json!(9), "サーバの id をそのまま返す");
        assert_eq!(sent[1]["error"]["code"], json!(-32601));
    }

    #[test]
    fn test_request_past_the_streaming_limit_between_notifications_reports_it() {
        // 対照は `test_request_skips_notifications_arriving_before_the_response`。期限が無ければ
        // 同じ並びで応答を受け取れる。期限を 0 にすると、通知を 1 通捌いた時点で超えている
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":3}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#,
        ]);
        let mut connection = connection_over(&server_output).with_streaming_limit(Duration::ZERO);

        let error = connection
            .request(HoverRequest::METHOD, None)
            .expect_err("通知だけが続くうちに期限を過ぎる");

        assert!(
            matches!(
                &error,
                ConnectionError::StreamingLimitExceeded {
                    awaited: Awaited::Response { method },
                    waited,
                    streamed: Streamed::OtherMessages,
                } if method == HoverRequest::METHOD && *waited == Duration::ZERO
            ),
            "{error:?}"
        );
    }

    /// 応答のフレームを 2 回に分けて渡す読み口。2 回目は、1 回目を読み切ってから届く。
    fn response_arriving_in_two_pieces() -> io::Chain<&'static [u8], &'static [u8]> {
        let first: &'static [u8] = b"Content-Length: 41\r\n\r\n{\"jsonrpc\":\"2.0\",";
        let second: &'static [u8] = br#""id":1,"result":{"a":1}}"#;
        io::Read::chain(first, second)
    }

    #[test]
    fn test_request_whose_response_frame_is_unfinished_past_the_streaming_limit_reports_it() {
        // 1 フレームを少しずつ送り続けるサーバ。フレームを読み終わる前に期限を見なければ、
        // 1 通を捌いた後の確認まで届かない
        let mut connection = Connection::new(response_arriving_in_two_pieces(), Vec::new())
            .with_streaming_limit(Duration::ZERO);

        let error = connection
            .request(HoverRequest::METHOD, None)
            .expect_err("フレームを読み終わる前に期限を過ぎる");

        assert!(
            matches!(
                &error,
                ConnectionError::StreamingLimitExceeded {
                    awaited: Awaited::Response { method },
                    waited,
                    streamed: Streamed::UnfinishedFrame,
                } if method == HoverRequest::METHOD && *waited == Duration::ZERO
            ),
            "{error:?}"
        );
    }

    #[test]
    fn test_request_within_the_streaming_limit_reads_a_response_frame_arriving_in_pieces() {
        // 期限を時刻と照らさず、続きを待っただけで落とすと、正常に遅いサーバを殺す
        let mut connection = Connection::new(response_arriving_in_two_pieces(), Vec::new())
            .with_streaming_limit(Duration::from_secs(3600));

        let result = connection
            .request(HoverRequest::METHOD, None)
            .expect("応答を受け取れる");

        assert_eq!(result, json!({"a": 1}));
    }

    #[test]
    fn test_request_without_a_streaming_limit_reads_a_response_frame_arriving_in_pieces() {
        let mut connection = Connection::new(response_arriving_in_two_pieces(), Vec::new());

        let result = connection
            .request(HoverRequest::METHOD, None)
            .expect("応答を受け取れる");

        assert_eq!(result, json!({"a": 1}));
    }

    #[test]
    fn test_request_answered_first_is_not_cut_by_the_streaming_limit() {
        // 期限を確かめるのは、待っている応答でないものを捌いた後と、フレームの途中で続きを
        // 待った後だけ。1 回で揃った最初の応答まで期限で落とすと、期限の長さに関わらず速いサーバを殺す
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#]);
        let mut connection = connection_over(&server_output).with_streaming_limit(Duration::ZERO);

        let result = connection
            .request(HoverRequest::METHOD, None)
            .expect("応答を受け取れる");

        assert_eq!(result, json!({"a": 1}));
    }

    #[test]
    fn test_request_with_a_response_for_another_id_reports_it() {
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":9,"result":{"a":1}}"#]);
        let mut connection = connection_over(&server_output);

        let error = connection
            .request("initialize", None)
            .expect_err("対応付けられない");

        assert!(matches!(
            error,
            ConnectionError::UnexpectedResponse { expected, received }
                if expected == RequestId::first() && received.number() == 9
        ));
    }

    #[test]
    fn test_request_with_an_error_response_reports_the_server_failure() {
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unknown method"}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        let error = connection.request("hover", None).expect_err("失敗が返る");

        assert!(matches!(
            error,
            ConnectionError::ServerFailure { method, failure }
                if method == "hover" && failure.code == -32601
        ));
    }

    #[test]
    fn test_request_advances_the_id_for_the_next_request() {
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":1,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":null}"#,
        ]);
        let mut connection = connection_over(&server_output);

        connection.request("shutdown", None).expect("1 回目の応答");
        connection.request("shutdown", None).expect("2 回目の応答");

        assert_eq!(sent_ids(&connection.writer), vec![1, 2]);
    }

    #[test]
    fn test_handshake_returns_the_server_capabilities() {
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"hoverProvider":true}}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        let capabilities = connection.handshake(&workspace_root()).expect("握手できる");

        assert_eq!(
            capabilities.hover_provider,
            Some(HoverProviderCapability::Simple(true))
        );
    }

    #[test]
    fn test_handshake_sends_initialized_after_the_initialize_response() {
        // 先に initialized を送っていると、ここで順番が入れ替わる
        let server_output =
            frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#]);
        let mut connection = connection_over(&server_output);

        connection.handshake(&workspace_root()).expect("握手できる");

        assert_eq!(
            sent_methods(&connection.writer),
            vec!["initialize", "initialized"]
        );
    }

    #[test]
    fn test_handshake_with_a_result_that_is_not_an_initialize_result_reports_it() {
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":3}"#]);
        let mut connection = connection_over(&server_output);

        let error = connection
            .handshake(&workspace_root())
            .expect_err("読めない");

        assert!(matches!(
            error,
            ConnectionError::MalformedResult { method, .. } if method == "initialize"
        ));
    }

    #[test]
    fn test_handshake_names_the_workspace_root_as_the_root_uri() {
        // 根を渡していないと、サーバは開いたファイルがどのプロジェクトのものか決められない
        let server_output =
            frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#]);
        let mut connection = connection_over(&server_output);
        let root = workspace_root();

        connection.handshake(&root).expect("握手できる");

        let sent = sent_payloads(&connection.writer);
        assert_eq!(sent[0]["params"]["rootUri"], json!(root.uri().as_str()));
    }

    #[test]
    fn test_handshake_declares_call_hierarchy_as_a_client_capability() {
        // 宣言しないと typescript-language-server は callHierarchyProvider を広告せず、
        // 呼び出し先に答えられるサーバを `NotSupported` と読むことになる
        let server_output =
            frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#]);
        let mut connection = connection_over(&server_output);

        connection.handshake(&workspace_root()).expect("握手できる");

        let sent = sent_payloads(&connection.writer);
        assert_eq!(
            sent[0]["params"]["capabilities"]["textDocument"]["callHierarchy"],
            json!({ "dynamicRegistration": false })
        );
    }

    #[test]
    fn test_synchronize_index_asks_the_server_to_wait_for_its_index() {
        // index を付けないと、sourcekit-lsp はビルド設定の更新だけを待って答える
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":{}}"#]);
        let mut connection = connection_over(&server_output);

        connection.synchronize_index().expect("待ち終えられる");

        let sent = sent_payloads(&connection.writer);
        assert_eq!(sent[0]["method"], json!("workspace/synchronize"));
        assert_eq!(sent[0]["params"], json!({"index": true}));
    }

    #[test]
    fn test_synchronize_index_with_a_server_that_lacks_the_request_goes_on() {
        // 要求を持たない版は待たせられないだけで、問い合わせそのものは送れる
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"method not found"}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        connection
            .synchronize_index()
            .expect("持たない要求は飛ばして進む");
    }

    #[test]
    fn test_synchronize_index_with_another_failure_reports_it() {
        let server_output = frames_of(&[
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"internal"}}"#,
        ]);
        let mut connection = connection_over(&server_output);

        let error = connection
            .synchronize_index()
            .expect_err("待てなかった理由を握りつぶさない");

        assert!(
            matches!(
                &error,
                ConnectionError::ServerFailure { method, failure }
                    if method == "workspace/synchronize" && failure.code == -32603
            ),
            "{error:?}"
        );
    }

    #[test]
    fn test_open_document_sends_what_the_server_needs_to_read_it() {
        let mut connection = connection_over(&[]);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");

        connection.open_document(&document).expect("送れる");

        let sent = sent_payloads(&connection.writer);
        assert_eq!(sent.len(), 1, "didOpen 1 通");
        assert_eq!(sent[0]["method"], json!("textDocument/didOpen"));
        let opened = &sent[0]["params"]["textDocument"];
        assert_eq!(opened["uri"], json!(document.uri().as_str()));
        assert_eq!(opened["languageId"], json!("typescript"));
        assert_eq!(opened["version"], json!(1));
        assert_eq!(opened["text"], json!("export const a = 1;"));
    }

    #[test]
    fn test_open_document_that_is_already_open_sends_nothing() {
        // 候補ペアは同じファイルを何度も指す。素直に送ると didOpen が重なる
        let mut connection = connection_over(&[]);
        let opened_twice = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        let another = document_of("tests/fixtures/inventory/reorder.ts", "export const b = 2;");

        connection.open_document(&opened_twice).expect("送れる");
        connection.open_document(&opened_twice).expect("送れる");
        connection.open_document(&another).expect("送れる");

        let sent = sent_payloads(&connection.writer);
        let opened_uris: Vec<&Value> = sent
            .iter()
            .map(|payload| &payload["params"]["textDocument"]["uri"])
            .collect();
        assert_eq!(
            opened_uris,
            vec![
                &json!(opened_twice.uri().as_str()),
                &json!(another.uri().as_str())
            ]
        );
    }

    #[test]
    fn test_close_document_names_the_document_it_closes() {
        let mut connection = connection_over(&[]);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");

        connection.close_document(&document).expect("送れる");

        let sent = sent_payloads(&connection.writer);
        assert_eq!(sent.len(), 2, "didOpen と didClose の 2 通");
        assert_eq!(sent[1]["method"], json!("textDocument/didClose"));
        assert_eq!(
            sent[1]["params"]["textDocument"]["uri"],
            json!(document.uri().as_str())
        );
    }

    #[test]
    fn test_close_document_that_is_not_open_sends_nothing() {
        // 開いていないドキュメントを閉じさせると、サーバは知らない URI を受け取る
        let mut connection = connection_over(&[]);
        let opened = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        let never_opened =
            document_of("tests/fixtures/inventory/reorder.ts", "export const b = 2;");
        connection.open_document(&opened).expect("送れる");

        connection.close_document(&never_opened).expect("送れる");
        connection.close_document(&opened).expect("送れる");

        let closed_uris: Vec<Value> = sent_payloads(&connection.writer)
            .iter()
            .filter(|payload| payload["method"] == json!("textDocument/didClose"))
            .map(|payload| payload["params"]["textDocument"]["uri"].clone())
            .collect();
        assert_eq!(closed_uris, vec![json!(opened.uri().as_str())]);
    }

    #[test]
    fn test_close_document_after_it_was_closed_sends_nothing() {
        // 閉じた記録が残っていると、2 回目の didClose がそのまま出ていく
        let mut connection = connection_over(&[]);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");
        connection.close_document(&document).expect("送れる");

        connection.close_document(&document).expect("送れる");

        assert_eq!(
            sent_methods(&connection.writer),
            vec!["textDocument/didOpen", "textDocument/didClose"]
        );
    }

    #[test]
    fn test_open_document_after_it_was_closed_sends_it_again() {
        // 開いた記録が残っていると、閉じた後に開き直せない
        let mut connection = connection_over(&[]);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");
        connection.close_document(&document).expect("送れる");

        connection.open_document(&document).expect("送れる");

        assert_eq!(
            sent_methods(&connection.writer),
            vec![
                "textDocument/didOpen",
                "textDocument/didClose",
                "textDocument/didOpen"
            ]
        );
    }

    /// テストが指す位置。行頭から数えた列で組み立てる。
    fn position_after(line_number: usize, preceding: &str) -> SourcePosition {
        SourcePosition::from_preceding_text(line(line_number), preceding)
    }

    /// hover の応答 1 通分の payload。
    fn hover_response(id: u64, signature: &str) -> String {
        let contents = json!({
            "kind": "markdown",
            "value": format!("\n```typescript\n{signature}\n```\n"),
        });

        json!({"jsonrpc": "2.0", "id": id, "result": {"contents": contents}}).to_string()
    }

    #[test]
    fn test_hover_returns_the_signature_the_server_answered() {
        let server_output = frames_of(&[&hover_response(1, "function decl(a: string): number")]);
        let mut connection = connection_over(&server_output);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");

        let signature = connection
            .hover(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert_eq!(
            signature,
            HoverOutcome::Answered(signature_text("function decl(a: string): number"))
        );
    }

    #[test]
    fn test_hover_names_the_document_and_the_position_it_asks_about() {
        // 行は 0 始まりに直して送る。1 始まりのまま送ると 1 行下を見ることになる
        let server_output = frames_of(&[&hover_response(1, "function decl(a: string): number")]);
        let mut connection = connection_over(&server_output);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");

        connection
            .hover(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        let sent = sent_payloads(&connection.writer);
        let asked = sent
            .iter()
            .find(|payload| payload["method"] == json!("textDocument/hover"))
            .expect("hover を送っている");
        assert_eq!(
            asked["params"]["textDocument"]["uri"],
            json!(document.uri().as_str())
        );
        assert_eq!(
            asked["params"]["position"],
            json!({"line": 4, "character": 16})
        );
    }

    #[test]
    fn test_hover_where_the_server_has_no_answer_returns_nothing() {
        // 対照は上のテスト。同じ位置で、サーバが null を返す側
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":null}"#]);
        let mut connection = connection_over(&server_output);
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");

        let signature = connection
            .hover(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert_eq!(signature, HoverOutcome::NoAnswer);
    }

    #[test]
    fn test_hover_answered_while_the_server_is_still_working_asks_again_when_it_finished() {
        // 読み込みの前でもサーバは答えるが、**推論された型には `any` が綴られる**
        // （typescript-language-server 6.0.0 で実測）。`any` は型として読める綴りなので、
        // 1 通目をそのまま返すと比較まで進み、中身の違う 2 つが単一化可能に出る
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &hover_response(1, "(getter) Holder.value: any"),
            &progress_end_notification("loading"),
            &hover_response(2, "(getter) Holder.value: Result"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .hover(&document, position_after(5, "  get "))
            .expect("応答を受け取れる");

        assert_eq!(
            outcome,
            HoverOutcome::Answered(signature_text("(getter) Holder.value: Result")),
            "読み込みが終わってから尋ね直した綴りを返す"
        );
    }

    #[test]
    fn test_hover_with_attempts_beyond_the_phases_waits_through_several_progress_phases_and_content_modified()
     {
        let server_output = frames_of(&[
            &progress_begin_notification("fetching"),
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32801,"message":"content modified"}}"#,
            &progress_end_notification("fetching"),
            &progress_begin_notification("crate-graph"),
            &hover_response(2, "old answer"),
            &progress_end_notification("crate-graph"),
            &progress_begin_notification("roots"),
            &hover_response(3, "partial answer"),
            &progress_end_notification("roots"),
            &hover_response(4, "fn ready()"),
        ]);
        // 既定の 3 回では 3 つ目の作業の途中で尽きる。上限を作業の数より広く取り、
        // 上限ではなく落ち着いた答えで止まることを 4 回目の要求で確かめる
        const ATTEMPTS_BEYOND_PHASES: usize = 8;
        let mut connection =
            connection_over(&server_output).with_settled_attempts(ATTEMPTS_BEYOND_PHASES);
        let document = opened_document(&mut connection);

        let outcome = connection
            .hover(&document, position_after(5, "export function "))
            .expect("インデックス完了後に尋ねられる");

        assert_eq!(
            outcome,
            HoverOutcome::Answered(signature_text("fn ready()"))
        );
        assert_eq!(
            sent_methods(&connection.writer)
                .iter()
                .filter(|method| *method == HoverRequest::METHOD)
                .count(),
            4
        );
    }

    #[test]
    fn test_hover_that_never_settles_does_not_return_a_partial_spelling() {
        // 対照は上のテスト。最後の答えも綴りを持っているが、**その答えを返している間も
        // 作業が動いている**。読み込み前の綴りを最終的なシグナルとして返すと、
        // `any` どうしが重なって偽陽性になる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading-first"),
            &progress_begin_notification("loading-first"),
            &hover_response(1, "(getter) Holder.value: any"),
            &progress_end_notification("loading-first"),
            &progress_create_request(10, "loading-next"),
            &progress_begin_notification("loading-next"),
            &hover_response(2, "(getter) Holder.value: any"),
            &progress_end_notification("loading-next"),
            &progress_create_request(11, "loading-more"),
            &progress_begin_notification("loading-more"),
            &hover_response(3, "(getter) Holder.value: any"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .hover(&document, position_after(5, "  get "))
            .expect("応答を受け取れる");

        assert_eq!(
            outcome,
            HoverOutcome::ServerStillWorking,
            "落ち着かなかったことを名前で返す"
        );
    }

    #[test]
    fn test_hover_answered_without_any_work_asks_once() {
        // 落ち着いているときに往復が増えると、チャンクごと・型名ごとに尋ねる hover で
        // 積み上がる。**尋ね直すのは作業に触れたときだけ**
        let server_output = frames_of(&[&hover_response(1, "(getter) Holder.value: Result")]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        connection
            .hover(&document, position_after(5, "  get "))
            .expect("応答を受け取れる");

        let asked = sent_payloads(&connection.writer)
            .iter()
            .filter(|payload| payload["method"] == json!("textDocument/hover"))
            .count();
        assert_eq!(asked, 1, "作業が動いていなければ 1 往復で済ませる");
    }

    #[test]
    fn test_hover_on_a_document_that_was_not_opened_is_refused_before_it_is_sent() {
        // 送ってしまうとサーバは知らない URI に null を返し、「型が無い」と区別が付かない
        let mut connection = connection_over(&[]);
        let never_opened =
            document_of("tests/fixtures/inventory/reorder.ts", "export const b = 2;");

        let error = connection
            .hover(&never_opened, position_after(5, "export function "))
            .expect_err("送らずに断る");

        assert!(matches!(
            error,
            ConnectionError::DocumentNotOpen { uri } if uri == *never_opened.uri()
        ));
        assert!(
            sent_payloads(&connection.writer).is_empty(),
            "断ったので 1 通も送っていない"
        );
    }

    #[test]
    fn test_shutdown_sends_exit_after_the_shutdown_response() {
        // exit だけを先に送るとサーバは異常終了として扱う
        let server_output = frames_of(&[r#"{"jsonrpc":"2.0","id":1,"result":null}"#]);
        let mut connection = connection_over(&server_output);

        connection.shutdown().expect("終了できる");

        assert_eq!(sent_methods(&connection.writer), vec!["shutdown", "exit"]);
    }

    #[test]
    fn test_request_after_the_server_closed_reports_it() {
        let mut connection = connection_over(&[]);

        let error = connection
            .request("shutdown", None)
            .expect_err("応答が無い");

        assert!(matches!(
            error,
            ConnectionError::Framing(FramingError::ServerClosed)
        ));
    }

    /// 参照元 1 件を返す応答。
    fn references_response(id: u64, uri: &str) -> String {
        location_response(id, uri)
    }

    /// 場所 1 件を返す応答。references / definition / implementation が同じ形で返す。
    fn location_response(id: u64, uri: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":[{{"uri":"{uri}","range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":1}}}}}}]}}"#
        )
    }

    /// 宣言の場所が無いという応答。
    fn no_type_definition_response(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"result":null}}"#)
    }

    /// 参照元が 1 件も無いという応答。
    fn no_references_response(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"result":[]}}"#)
    }

    /// サーバが作業を始めるときに送ってくる要求。
    fn progress_create_request(id: u64, token: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"window/workDoneProgress/create","params":{{"token":"{token}"}}}}"#
        )
    }

    /// その作業が始まったという通知。
    fn progress_begin_notification(token: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","method":"$/progress","params":{{"token":"{token}","value":{{"kind":"begin","title":"読み込み"}}}}}}"#
        )
    }

    /// 題を指定して、その作業が始まったという通知。
    fn progress_begin_notification_titled(token: &str, title: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","method":"$/progress","params":{{"token":"{token}","value":{{"kind":"begin","title":"{title}"}}}}}}"#
        )
    }

    /// その作業が終わったという通知。
    fn progress_end_notification(token: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","method":"$/progress","params":{{"token":"{token}","value":{{"kind":"end"}}}}}}"#
        )
    }

    /// その作業の途中経過の通知。
    fn progress_report_notification(token: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","method":"$/progress","params":{{"token":"{token}","value":{{"kind":"report","message":"索引付け"}}}}}}"#
        )
    }

    /// 参照元を尋ねられる状態のドキュメント。
    fn opened_document<R: BufRead>(connection: &mut Connection<R, Vec<u8>>) -> SourceDocument {
        let document = document_of("tests/fixtures/billing/discount.ts", "export const a = 1;");
        connection.open_document(&document).expect("送れる");
        document
    }

    #[test]
    fn test_waiting_for_running_progress_past_the_streaming_limit_reports_it() {
        // 途中経過だけを流し続けて終わりを送らないサーバ。期限が無ければ回り続ける。
        // 期限 0 では公開の問い合わせから届かない（始まりの通知も応答待ちの間に届き、
        // そちらが先に期限で落ちる）ので、作業を待つ口を直接呼ぶ
        let server_output = frames_of(&[
            &progress_begin_notification("indexing"),
            &progress_report_notification("indexing"),
            &progress_end_notification("indexing"),
        ]);
        let mut connection = connection_over(&server_output).with_streaming_limit(Duration::ZERO);
        connection
            .handled_message(None)
            .expect("始まりの通知を読める");

        let error = connection
            .wait_for_running_progress()
            .expect_err("途中経過だけが続くうちに期限を過ぎる");

        assert!(
            matches!(
                &error,
                ConnectionError::StreamingLimitExceeded {
                    awaited: Awaited::RunningProgress,
                    waited,
                    streamed: Streamed::OtherMessages,
                } if *waited == Duration::ZERO
            ),
            "{error:?}"
        );
    }

    #[test]
    fn test_waiting_for_running_progress_that_ends_is_not_cut_by_the_streaming_limit() {
        // 待っていた終わりは「待っているもの」。捌いた直後に期限を確かめると、期限の長さに
        // 関わらず、間に合った作業まで落とす
        let server_output = frames_of(&[
            &progress_begin_notification("indexing"),
            &progress_end_notification("indexing"),
        ]);
        let mut connection = connection_over(&server_output).with_streaming_limit(Duration::ZERO);
        connection
            .handled_message(None)
            .expect("始まりの通知を読める");

        connection
            .wait_for_running_progress()
            .expect("終わりの通知で抜ける");
    }

    #[test]
    fn test_waiting_for_running_progress_whose_end_frame_is_unfinished_past_the_streaming_limit_reports_it()
     {
        // 作業の終わりを待つ間も、1 フレームを少しずつ送られれば 1 通を捌いた後の確認まで届かない
        let begin = frames_of(&[&progress_begin_notification("indexing")]);
        let end = frames_of(&[&progress_end_notification("indexing")]);
        let (end_head, end_tail) = end.split_at(end.len() / 2);
        let mut head = begin;
        head.extend_from_slice(end_head);
        let reader = io::Read::chain(head.as_slice(), end_tail);
        let mut connection =
            Connection::new(reader, Vec::new()).with_streaming_limit(Duration::ZERO);
        connection
            .handled_message(None)
            .expect("始まりの通知を読める");

        let error = connection
            .wait_for_running_progress()
            .expect_err("終わりのフレームを読み終わる前に期限を過ぎる");

        assert!(
            matches!(
                &error,
                ConnectionError::StreamingLimitExceeded {
                    awaited: Awaited::RunningProgress,
                    streamed: Streamed::UnfinishedFrame,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn test_waiting_for_running_progress_without_a_streaming_limit_reaches_the_end() {
        // 対照は上のテスト。同じ並びでも、期限が無ければ終わりの通知まで読み進める
        let server_output = frames_of(&[
            &progress_begin_notification("indexing"),
            &progress_report_notification("indexing"),
            &progress_end_notification("indexing"),
        ]);
        let mut connection = connection_over(&server_output);
        connection
            .handled_message(None)
            .expect("始まりの通知を読める");

        connection
            .wait_for_running_progress()
            .expect("終わりの通知まで読める");
    }

    #[test]
    fn test_references_returns_the_files_the_server_answered() {
        let server_output = frames_of(&[&references_response(
            1,
            "file:///repo/src/billing/invoice.ts",
        )]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        let ReferencesOutcome::Answered(paths) = outcome else {
            panic!("参照元が返る: {outcome:?}");
        };
        assert_eq!(
            paths
                .iter()
                .map(|reference| reference.path().to_path_buf())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("/repo/src/billing/invoice.ts")]
        );
    }

    #[test]
    fn test_references_answered_while_the_server_is_still_working_asks_again_when_it_finished() {
        // サーバは読み込みの途中でも答えるが、まだ見ていないファイルの参照元は入らない。
        // 1 通目の空の答えをそのまま返すと、「呼び出し元が無い」と読める
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &no_references_response(1),
            &progress_end_notification("loading"),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "読み込みが終わってから尋ね直した答えを返す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_answered_after_work_that_began_and_ended_asks_again() {
        // **作業が始まって終わるまでが、応答より先に届く**（実測で起きる）。
        // 「今動いているか」だけを見ていると、読み込み前に計算された答えを
        // 何も動いていない状態で受け取り、そのまま最終の答えにしてしまう
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &progress_end_notification("loading"),
            &no_references_response(1),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "作業に触れていない答えを返す: {outcome:?}"
        );
    }

    /// テストで問い合わせ自身が始める作業として渡す題。
    const QUERY_PROGRESS_TITLE: &str = "問い合わせの作業";

    /// 問い合わせ自身が始めて終える作業（create → begin → end）が応答の前に届き、
    /// その後に空の答えと 1 件の答えが続く並び。
    fn query_progress_then_empty_then_one_reference() -> Vec<u8> {
        frames_of(&[
            &progress_create_request(9, "query"),
            &progress_begin_notification_titled("query", QUERY_PROGRESS_TITLE),
            &progress_end_notification("query"),
            &no_references_response(1),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ])
    }

    #[test]
    fn test_references_touched_only_by_query_progress_takes_that_answer() {
        // jdtls は callHierarchy のたびに、応答の前に作業を始めて終える。それを読み込みと
        // 同じく捨てると、何回尋ねても落ち着かない
        let server_output = query_progress_then_empty_then_one_reference();
        let mut connection =
            connection_over(&server_output).with_query_progress_titles(&[QUERY_PROGRESS_TITLE]);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::NoAnswer),
            "問い合わせの作業に触れただけの 1 通目を採る: {outcome:?}"
        );
    }

    #[test]
    fn test_references_touched_by_progress_with_another_title_asks_again() {
        // 対照は上のテスト。題が一覧の題で始まるだけの作業は、読み込みとして捨てる。
        // 前方一致で見ると、サーバが同じ語で始まる題を読み込みに使ったときに途中の答えを採る
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification_titled("loading", "問い合わせの作業 2"),
            &progress_end_notification("loading"),
            &no_references_response(1),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection =
            connection_over(&server_output).with_query_progress_titles(&[QUERY_PROGRESS_TITLE]);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "題が一覧に無い作業に触れた答えは捨てて尋ね直す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_touched_by_query_progress_and_other_work_asks_again() {
        // 問い合わせの作業と読み込みが同じ回に始まって終わる。問い合わせの作業を
        // 除いても読み込みに触れているので、1 通目を採ると見ていないファイルの分が抜ける
        let server_output = frames_of(&[
            &progress_create_request(10, "loading"),
            &progress_begin_notification("loading"),
            &progress_create_request(9, "query"),
            &progress_begin_notification_titled("query", QUERY_PROGRESS_TITLE),
            &progress_end_notification("query"),
            &progress_end_notification("loading"),
            &no_references_response(1),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection =
            connection_over(&server_output).with_query_progress_titles(&[QUERY_PROGRESS_TITLE]);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "読み込みにも触れた答えは捨てて尋ね直す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_with_query_progress_prepared_earlier_does_not_hide_other_work() {
        // 1 回目に用意された問い合わせの作業が 2 回目に始まり、同じ 2 回目に別の作業が
        // 用意されて捨てられる。問い合わせの作業の分を差し引く形で数えると、2 回目の
        // 別の作業と相殺して「触れていない」に見える
        let server_output = frames_of(&[
            &progress_create_request(9, "query"),
            &no_references_response(1),
            &progress_create_request(10, "loading"),
            &progress_end_notification("loading"),
            &progress_begin_notification_titled("query", QUERY_PROGRESS_TITLE),
            &progress_end_notification("query"),
            &no_references_response(2),
            &references_response(3, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection =
            connection_over(&server_output).with_query_progress_titles(&[QUERY_PROGRESS_TITLE]);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "2 回目は別の作業に触れているので捨てる: {outcome:?}"
        );
    }

    #[test]
    fn test_references_with_a_token_reused_by_query_progress_still_sees_the_earlier_work() {
        // 読み込みが終わった後、サーバが同じ token を問い合わせの作業に使い回す。
        // その token の記録をすべて外すと、読み込みに触れたことまで消える
        let server_output = frames_of(&[
            &progress_create_request(9, "reused"),
            &progress_begin_notification("reused"),
            &progress_end_notification("reused"),
            &progress_create_request(10, "reused"),
            &progress_begin_notification_titled("reused", QUERY_PROGRESS_TITLE),
            &progress_end_notification("reused"),
            &no_references_response(1),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection =
            connection_over(&server_output).with_query_progress_titles(&[QUERY_PROGRESS_TITLE]);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "読み込みに触れた 1 通目は捨てる: {outcome:?}"
        );
    }

    #[test]
    fn test_references_answered_while_query_progress_is_running_asks_again() {
        // 問い合わせの作業でも、終わる前に答えが返れば捨てる。動いている間の答えは
        // その作業が見終える前のもの
        let server_output = frames_of(&[
            &progress_create_request(9, "query"),
            &progress_begin_notification_titled("query", QUERY_PROGRESS_TITLE),
            &no_references_response(1),
            &progress_end_notification("query"),
            &references_response(2, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection =
            connection_over(&server_output).with_query_progress_titles(&[QUERY_PROGRESS_TITLE]);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "動いている作業の終わりを待って尋ね直す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_interrupted_again_keeps_asking_until_no_work_is_running() {
        // 2 通目を返している間に別の作業が始まる（monorepo が次のプロジェクトを読むなど）。
        // 2 通目をそのまま返すと、まだ見ていないファイルの分が抜けた答えが最終になる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading-first"),
            &progress_begin_notification("loading-first"),
            &no_references_response(1),
            &progress_end_notification("loading-first"),
            &progress_create_request(10, "loading-next"),
            &progress_begin_notification("loading-next"),
            &no_references_response(2),
            &progress_end_notification("loading-next"),
            &references_response(3, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "作業が動いていないときの答えを返す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_that_never_settles_does_not_return_a_partial_answer() {
        // 対照は上のテスト。最後の答えは 1 件持っているが、**その答えを返している間も
        // 作業が動いている**。途中の答えを最終的なシグナルとして返すと、呼び出し元の
        // 分布が実際より狭く出る
        let server_output = frames_of(&[
            &progress_create_request(9, "loading-first"),
            &progress_begin_notification("loading-first"),
            &no_references_response(1),
            &progress_end_notification("loading-first"),
            &progress_create_request(10, "loading-next"),
            &progress_begin_notification("loading-next"),
            &no_references_response(2),
            &progress_end_notification("loading-next"),
            &progress_create_request(11, "loading-more"),
            &progress_begin_notification("loading-more"),
            &references_response(3, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::ServerStillWorking),
            "落ち着かなかったことを名前で返す: {outcome:?}"
        );
    }

    #[test]
    fn test_definition_asks_the_definition_of_the_name_not_its_type() {
        // 対照は typeDefinition。rust-analyzer はエイリアスに typeDefinition だと空を返すので、
        // 送る要求を取り違えると Rust の型名がすべて「宣言の場所を答えない」に倒れる
        let server_output = frames_of(&[&no_type_definition_response(1)]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .definition(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, DeclarationSiteOutcome::NoAnswer),
            "null は答えが無い: {outcome:?}"
        );
        assert_eq!(
            sent_methods(&connection.writer).last().map(String::as_str),
            Some("textDocument/definition")
        );
    }

    #[test]
    fn test_definition_answered_while_the_server_is_still_working_asks_again_when_it_finished() {
        // rust-analyzer は読み込みの途中にも definition に答え、まだ crate graph に無い
        // std の名前には空を返す。1 通目を採ると「宣言の場所を答えない」に倒れる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &no_type_definition_response(1),
            &progress_end_notification("loading"),
            &location_response(2, "file:///repo/src/fmt.rs"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .definition(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, DeclarationSiteOutcome::Answered(ref site) if site.path() == Path::new("/repo/src/fmt.rs")),
            "読み込みが終わってから尋ね直した場所を返す: {outcome:?}"
        );
    }

    #[test]
    fn test_definition_that_never_settles_does_not_return_an_answer_given_while_working() {
        // 対照は上のテスト。最後の答えも場所を持っているが、**その答えを返している間も
        // 作業が動いている**。途中の答えを採ると、空なら宣言が無いことに、場所なら
        // 読み込み前に見えていた宣言に倒れる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading-first"),
            &progress_begin_notification("loading-first"),
            &no_type_definition_response(1),
            &progress_end_notification("loading-first"),
            &progress_create_request(10, "loading-next"),
            &progress_begin_notification("loading-next"),
            &no_type_definition_response(2),
            &progress_end_notification("loading-next"),
            &progress_create_request(11, "loading-more"),
            &progress_begin_notification("loading-more"),
            &location_response(3, "file:///repo/src/fmt.rs"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .definition(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, DeclarationSiteOutcome::ServerStillWorking),
            "落ち着かなかったことを名前で返す: {outcome:?}"
        );
    }

    #[test]
    fn test_unique_definition_answered_while_the_server_is_still_working_asks_again() {
        // 配列長の定数を辿る経路。途中の空を採ると、定数が「宣言の場所を答えない」に倒れる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &no_type_definition_response(1),
            &progress_end_notification("loading"),
            &location_response(2, "file:///repo/src/limits.rs"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .unique_definition(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(
                outcome,
                declaration_site::UniqueDeclarationSiteOutcome::Unambiguous(
                    DeclarationSiteOutcome::Answered(ref site)
                ) if site.path() == Path::new("/repo/src/limits.rs")
            ),
            "読み込みが終わってから尋ね直した場所を返す"
        );
    }

    #[test]
    fn test_implementation_answered_while_work_ran_asks_again_when_it_finished() {
        // 読み込みの途中の空を採ると、impl を持つ trait が「impl の場所を答えない」に倒れる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &no_references_response(1),
            &progress_end_notification("loading"),
            &location_response(2, "file:///repo/src/show.rs"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .implementation(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ImplementationOutcome::Answered { ref sites, .. } if sites.len() == 1),
            "読み込みが終わってから尋ね直した impl を返す: {outcome:?}"
        );
        // 尋ね直しも definition ではなく implementation で送る
        assert_eq!(
            sent_methods(&connection.writer)
                .iter()
                .filter(|method| *method == GotoImplementation::METHOD)
                .count(),
            2
        );
    }

    #[test]
    fn test_implementation_that_never_settles_does_not_return_an_answer_given_while_working() {
        // 対照は上のテスト。答えを返している間も作業が動き続ける
        let server_output = frames_of(&[
            &progress_create_request(9, "loading-first"),
            &progress_begin_notification("loading-first"),
            &no_references_response(1),
            &progress_end_notification("loading-first"),
            &progress_create_request(10, "loading-next"),
            &progress_begin_notification("loading-next"),
            &no_references_response(2),
            &progress_end_notification("loading-next"),
            &progress_create_request(11, "loading-more"),
            &progress_begin_notification("loading-more"),
            &location_response(3, "file:///repo/src/show.rs"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .implementation(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ImplementationOutcome::ServerStillWorking),
            "落ち着かなかったことを名前で返す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_answered_while_work_prepared_earlier_ran_asks_again() {
        // token を用意するのは前の問い合わせ（typeDefinition）の最中で、**始まりと終わりだけが
        // 参照元を尋ねている間に届く**。用意した時点しか数えていないと、この並びで
        // 「何も起きなかった」ように見え、読み込み中の答えをそのまま採る
        //
        // **前の問い合わせに typeDefinition を置く。** hover は落ち着くまで尋ね直すので、
        // 用意されただけの作業が残っているうちは答えを返さない
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &no_type_definition_response(1),
            &progress_begin_notification("loading"),
            &progress_end_notification("loading"),
            &no_references_response(2),
            &references_response(3, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);
        connection
            .type_definition(&document, position_after(5, "export function "))
            .expect("typeDefinition に答えが返る");

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "前の問い合わせで用意された作業が動いたなら尋ね直す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_with_prepared_work_that_has_not_begun_does_not_settle() {
        // token を用意する要求は前の問い合わせ（typeDefinition）の最中に届き、**始まりの通知が
        // どの答えよりも後ろ**に並ぶ。用意されただけの作業を 1 度で忘れると、2 通目を
        // 「何も起きていない」と読んで、始まる前に計算された答えを採る
        //
        // **前の問い合わせに typeDefinition を置く。** hover は落ち着くまで尋ね直すので、
        // 用意されただけの作業が残っているうちは答えを返さない
        let server_output = frames_of(&[
            &progress_create_request(9, "prepared"),
            &no_type_definition_response(1),
            &no_references_response(2),
            &no_references_response(3),
            &no_references_response(4),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);
        connection
            .type_definition(&document, position_after(5, "export function "))
            .expect("typeDefinition に答えが返る");

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::ServerStillWorking),
            "用意されただけの作業が残るうちは落ち着いたことにしない: {outcome:?}"
        );
    }

    #[test]
    fn test_references_with_a_progress_that_never_begins_does_not_wait_for_it() {
        // token を作ってよいかの要求は、作業が始まったことを意味しない。始まりの通知が
        // 来ないまま捨てられた token を**待つ**と、終わりの来ない作業を待ち続ける。
        // 待たずに尋ね直し、上限まで落ち着かなければ名前で返す
        let server_output = frames_of(&[
            &progress_create_request(9, "abandoned"),
            &no_references_response(1),
            &no_references_response(2),
            &no_references_response(3),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::ServerStillWorking),
            "始まらない作業を待ち続けずに返す: {outcome:?}"
        );
    }

    #[test]
    fn test_references_after_a_query_that_did_not_settle_can_answer_again() {
        // 対照は上のテスト。**捨てられた token を次の問い合わせへ持ち越さない**。
        // 持ち越すと、その接続では参照元を二度と受け取れなくなる
        let server_output = frames_of(&[
            &progress_create_request(9, "abandoned"),
            &no_references_response(1),
            &no_references_response(2),
            &no_references_response(3),
            &references_response(4, "file:///repo/src/billing/invoice.ts"),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);
        connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        let outcome = connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        assert!(
            matches!(outcome, ReferencesOutcome::Answered(ref paths) if paths.len() == 1),
            "次の問い合わせは前の token に縛られない: {outcome:?}"
        );
    }

    #[test]
    fn test_references_answered_while_nothing_is_running_asks_only_once() {
        // 対照は上のテスト。作業が始まっていなければ待つものが無いので、1 往復で終わる。
        // 待ってしまうと、何も送ってこないサーバの前で止まる
        let server_output = frames_of(&[&no_references_response(1)]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        let asked = sent_methods(&connection.writer)
            .iter()
            .filter(|method| *method == References::METHOD)
            .count();
        assert_eq!(asked, 1);
    }

    #[test]
    fn test_references_accepts_the_progress_the_server_asks_to_create() {
        // 断る（method not found）と、サーバは進捗を送ってこない。送ってこなければ
        // 読み込み中かどうかが分からず、尋ね直す機会も無くなる
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            &progress_begin_notification("loading"),
            &no_references_response(1),
            &progress_end_notification("loading"),
            &no_references_response(2),
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        connection
            .references(&document, position_after(5, "export function "))
            .expect("応答を受け取れる");

        let sent = sent_payloads(&connection.writer);
        let answered = sent
            .iter()
            .find(|payload| payload["id"] == json!(9))
            .expect("進捗の要求に返している");
        assert_eq!(answered["result"], Value::Null);
    }

    #[test]
    fn test_references_with_a_progress_notification_it_cannot_read_reports_it() {
        // 読めない進捗を黙って捨てると、終わりの来ない作業を待ち続ける
        let server_output = frames_of(&[
            &progress_create_request(9, "loading"),
            r#"{"jsonrpc":"2.0","method":"$/progress","params":{"token":"loading"}}"#,
        ]);
        let mut connection = connection_over(&server_output);
        let document = opened_document(&mut connection);

        let error = connection
            .references(&document, position_after(5, "export function "))
            .expect_err("読み進められない");

        assert!(matches!(error, ConnectionError::MalformedParams { .. }));
    }
}
