//! ステージを呼ぶ順序。
//!
//! ここが持つのは順序だけで、読み込みは `Location`、切り出しは `Chunk` にある。
//! `syntax` は I/O を持たないので、読んだ結果を渡す形になる
//! （rules/coding.md 禁止事項 / rules/architecture.md「3 ステージのパイプライン」）。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::error::Error;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rayon::prelude::*;

use crate::classification::signal::{
    CalleeDomainOverlap, CallerDomainOverlap, DeclaredDomains, ImportOverlap, LeafDivergence,
    MeasuredCalleeDomains, MeasuredCallerDomains, SemanticsUnavailable, Signals,
    StructuralSimilarity, TypeSignatureMatch,
};
use crate::classification::{
    Classification, ConfiguredThresholds, classification_of, is_structurally_similar,
};
use crate::codebase::diff::{ChangedLines, DiffError, DiffSides, DiffTarget};
use crate::codebase::index::{IndexSources, WorkTreeDifference};
use crate::codebase::{CodebaseError, SourceLanguage, SourceTree};
use crate::domain_declaration::{AmbiguousDomain, DomainDeclarations, DomainName};
use crate::line_number::LineNumber;
use crate::location::Location;
use crate::lsp::{
    Client, ClientError, DocumentError, ProjectMembershipOutcome, ProjectRoot, ServerCommand,
    Session, SourceDocument, WorkspaceError, WorkspaceRoot,
};
use crate::semantics::callee_domain::{CalleeDomainsOutcome, callee_domains_outcome_of};
use crate::semantics::caller_domain::{
    CallerDomainsOutcome, ReferenceSources, caller_domains_outcome_of,
};
use crate::semantics::resolved_type::{
    RustDeclarationCache, SwiftDeclarationCache, TypeDeclaration, UnopenedReason, UnopenedTypeName,
    opened_type_names_of, traced_type_names_of,
};
use crate::semantics::type_signature::{
    TypeSignatureOutcome, UntracedReason, java_type_signature_outcome_of,
    rust_type_signature_outcome_of, swift_type_signature_outcome_of, type_signature_outcome_of,
};
use crate::source_position::SourcePosition;
use crate::syntax::chunk::{
    Chunk, ChunkingError, FileChunks, SwiftTestClasses, TestFunctions,
    has_xctest_extension_candidates,
};
use crate::syntax::import::ImportsUnavailable;
use crate::syntax::leaf_divergence::LeafComparison;
use crate::syntax::module_distance::ModuleDistance;
use crate::syntax::swift_package::{
    MANIFEST_FILE_NAME, SwiftTestPackages, SwiftTestTarget, SwiftTestTargetId,
    is_versioned_manifest_name,
};
use crate::syntax::tree::{Grammar, ParseError, SyntaxTree};
use crate::threshold::Threshold;

/// 比較する 2 箇所から切り出したチャンクと、その元になったファイルの中身。
///
/// **中身まで持つ**のは、Stage 2 が Stage 1 と同じ版をサーバへ見せるため。
/// 読み直すと、間で編集されたときに構造のシグナルと意味のシグナルが別の版から出て、
/// 覚えてある名前の位置が別の識別子を指すことすらある。読む回数が 1 回で済む利点もある。
#[derive(Debug)]
pub struct ChunkPair {
    chunk_a: Chunk,
    source_a: String,
    chunk_b: Chunk,
    source_b: String,
}

impl ChunkPair {
    /// 先に指定されたほうのチャンク。
    pub fn chunk_a(&self) -> &Chunk {
        &self.chunk_a
    }

    /// 後に指定されたほうのチャンク。
    pub fn chunk_b(&self) -> &Chunk {
        &self.chunk_b
    }
}

/// 比較する 2 箇所から、チャンクの組を取り出す。
///
/// **同じファイルの 2 箇所なら 1 回しか読まない。** 2 回読むと、間で編集されたときに
/// 1 つのファイルに 2 つの版ができる。`lsp::Session::open_document` は URI で
/// 重複を畳むのでサーバが見るのは先の版だけになり、**後のチャンクの名前の位置だけが
/// 別の版から来る**。
///
/// パスの比較は渡された `Location` 同士で行う。モジュール距離用のパスで読み込み位置を
/// 置き換えず、LSP へ渡す URI の組み立ても `lsp` に任せる。
///
/// # Errors
///
/// どちらかのファイルが読めない / どちらかのチャンクを切り出せないとき。
/// どちらの位置で失敗したかはエラーが持つ。
pub fn chunk_pair_of(
    location_a: &Location,
    location_b: &Location,
) -> Result<ChunkPair, ChunkPairError> {
    let in_one_file = location_a.path() == location_b.path();
    if in_one_file {
        return chunk_pair_in_one_file_of(location_a, location_b);
    }

    let (chunk_a, source_a) = chunk_at(location_a)?;
    let (chunk_b, source_b) = chunk_at(location_b)?;
    if !chunk_a.grammar().same_language_as(chunk_b.grammar()) {
        return Err(ChunkPairError::DifferentLanguages {
            location_a: location_a.clone(),
            location_b: location_b.clone(),
        });
    }

    Ok(ChunkPair {
        chunk_a,
        source_a,
        chunk_b,
        source_b,
    })
}

/// 1 つのファイルを読んで、その中の 2 箇所を切り出す。
///
/// # Errors
///
/// ファイルを読めない / どちらかのチャンクを切り出せないとき。
fn chunk_pair_in_one_file_of(
    location_a: &Location,
    location_b: &Location,
) -> Result<ChunkPair, ChunkPairError> {
    let source = read_source_at(location_a)?;
    let tree = syntax_tree_at(location_a, &source)?;

    Ok(ChunkPair {
        chunk_a: enclosing_chunk_at(location_a, &tree)?,
        source_a: source.clone(),
        chunk_b: enclosing_chunk_at(location_b, &tree)?,
        source_b: source,
    })
}

/// その位置のファイルを読んで、指定行を含む関数と、読んだ中身を返す。
///
/// パースはファイルにつき 1 回にする。チャンクの範囲も import の集合も同じ木から
/// 採るので、ソースを渡す形のままだと 1 箇所につき 2 回パースすることになる。
fn chunk_at(location: &Location) -> Result<(Chunk, String), ChunkPairError> {
    let source = read_source_at(location)?;
    let chunk = {
        let tree = syntax_tree_at(location, &source)?;

        enclosing_chunk_at(location, &tree)?
    };

    Ok((chunk, source))
}

/// その位置のファイルを読む。読める拡張子でなければ、そこで断る。
///
/// # Errors
///
/// 拡張子から grammar を選べない / ファイルを読めないとき。
fn read_source_at(location: &Location) -> Result<String, ChunkPairError> {
    // grammar を先に確かめる。読めない拡張子のファイルを読んでから断ると、
    // 読み込みの失敗と拡張子の失敗がどちらも「読めない」として並ぶ。
    Grammar::of_path(location.path()).ok_or_else(|| ChunkPairError::UnreadableExtension {
        location: location.clone(),
    })?;

    location
        .read_source()
        .map_err(|cause| ChunkPairError::SourceUnreadable {
            location: location.clone(),
            cause,
        })
}

/// 読んだ中身を、その位置の拡張子が決める grammar で構文木にする。
///
/// # Errors
///
/// 拡張子から grammar を選べない / 構文木にできないとき。
fn syntax_tree_at<'a>(
    location: &Location,
    source: &'a str,
) -> Result<SyntaxTree<'a>, ChunkPairError> {
    let grammar =
        Grammar::of_path(location.path()).ok_or_else(|| ChunkPairError::UnreadableExtension {
            location: location.clone(),
        })?;

    SyntaxTree::from_source(source, grammar).map_err(|cause| ChunkPairError::SourceUnparsable {
        location: location.clone(),
        cause,
    })
}

/// 構文木から、その位置を含む関数を切り出す。
///
/// # Errors
///
/// 指定位置を含む関数が無い / その関数に構文エラーがあるとき。
fn enclosing_chunk_at(location: &Location, tree: &SyntaxTree<'_>) -> Result<Chunk, ChunkPairError> {
    Chunk::find_enclosing(location, tree).map_err(|cause| ChunkPairError::ChunkingFailed {
        location: location.clone(),
        cause,
    })
}

/// チャンクの組から、判定の材料になるシグナルを測る。
///
/// 測れなかったシグナルは、その理由を持つバリアントで返る（値は埋めない）。
/// **測るのはここ、判定は `classification`** という分担にする
/// (`rules/architecture.md`「3 ステージのパイプライン」)。
/// 距離を測るため、チャンクのパスは両方とも絶対パスか同じ起点からの相対パスとする。
pub fn signals_of(chunk_a: &Chunk, chunk_b: &Chunk) -> Signals {
    signals_with_paths_of(chunk_a, chunk_b, [chunk_a.path(), chunk_b.path()])
}

fn signals_with_paths_of(
    chunk_a: &Chunk,
    chunk_b: &Chunk,
    [path_a, path_b]: [&Path; 2],
) -> Signals {
    Signals::new(
        structural_similarity_of(chunk_a, chunk_b),
        leaf_divergence_of(chunk_a, chunk_b),
        import_overlap_of(chunk_a, chunk_b),
        ModuleDistance::between(path_a, path_b),
    )
}

/// `distance_paths` で測ったシグナルに、2 つのファイルが当たった `dryguard.toml` の宣言を重ねる。
///
/// `declared_a` / `declared_b` はそれぞれのファイルが当たった宣言。**どちらかが当たれば
/// モジュール距離を段数ではなく宣言で比べる**（宣言が推定に勝つ）。
fn declared_signals_of(
    (chunk_a, declared_a): (&Chunk, Option<&DomainName>),
    (chunk_b, declared_b): (&Chunk, Option<&DomainName>),
    distance_paths: [&Path; 2],
) -> Signals {
    let signals = signals_with_paths_of(chunk_a, chunk_b, distance_paths);

    match DeclaredDomains::new(declared_a.cloned(), declared_b.cloned()) {
        Some(declared) => signals.with_declared_domains(declared),
        None => signals,
    }
}

/// そのファイルが当たった宣言。**名前の違う 2 つに当たれば、判定の前に止める。**
///
/// # Errors
///
/// 名前の違う 2 つの宣言に当たったとき。比べる 2 つのファイル（`scan` なら走査対象
/// すべて）は **LSP に尋ねる前に分かる**ので、参照元のように「測れない」へ倒さず
/// `Err` にする。`dryguard.toml` を直すまで、そのファイルの判定を出さない。
fn declared_domain_of(
    path: &Path,
    declarations: &DomainDeclarations,
) -> Result<Option<DomainName>, AmbiguousDomain> {
    Ok(declarations.declared_domain_of(path)?.cloned())
}

/// 正規化トークン列の似かた。どちらかにトークンが無ければ測れない。
fn structural_similarity_of(chunk_a: &Chunk, chunk_b: &Chunk) -> StructuralSimilarity {
    let (Some(tokens_a), Some(tokens_b)) = (chunk_a.tokens(), chunk_b.tokens()) else {
        return StructuralSimilarity::NoTokens;
    };

    StructuralSimilarity::Measured(tokens_a.similarity_with(tokens_b))
}

/// 位置が揃う 2 つのチャンクの、同じ位置の葉の綴りの違い。
/// どちらかにトークンが無ければ比べない（[`structural_similarity_of`] と同じ扱い）。
fn leaf_divergence_of(chunk_a: &Chunk, chunk_b: &Chunk) -> LeafDivergence {
    if chunk_a.tokens().is_none() || chunk_b.tokens().is_none() {
        return LeafDivergence::NoTokens;
    }

    match chunk_a.leaves().compared_with(chunk_b.leaves()) {
        LeafComparison::NoDivergence => LeafDivergence::NoDivergence,
        LeafComparison::Diverged(divergent) => LeafDivergence::Diverged(divergent),
        LeafComparison::UnalignedTokens => LeafDivergence::UnalignedTokens,
    }
}

/// 依存先集合の Jaccard 係数。どちらかのファイルで集合を作れなければ測れない。
///
/// **両側とも作れなかったときは、次にすることが多いほうの理由を出す。**
/// 読み取れなかったのは dryguard 側の穴、綴りが曖昧なのはこのツールでは測れない
/// 書き方、宣言が無いのはそういうファイル、の順に効く
/// (`rules/architecture.md`「理由は落とさない」)。
fn import_overlap_of(chunk_a: &Chunk, chunk_b: &Chunk) -> ImportOverlap {
    match (chunk_a.imports(), chunk_b.imports()) {
        (Ok(imports_a), Ok(imports_b)) => ImportOverlap::Measured(imports_a.jaccard(imports_b)),
        (Err(unreadable @ ImportsUnavailable::UnreadableDeclaration { .. }), _)
        | (_, Err(unreadable @ ImportsUnavailable::UnreadableDeclaration { .. })) => {
            ImportOverlap::Unavailable(unreadable)
        }
        (Err(ImportsUnavailable::ReboundSpelling), _)
        | (_, Err(ImportsUnavailable::ReboundSpelling)) => {
            ImportOverlap::Unavailable(ImportsUnavailable::ReboundSpelling)
        }
        (Err(cause), _) | (_, Err(cause)) => ImportOverlap::Unavailable(cause),
    }
}

/// 候補ペアについて、Stage 1 と Stage 2 の両方を測った結果。
///
/// Stage 2 へ届かなかった理由を一緒に持つ。シグナルの側は
/// [`SemanticsUnavailable`] のどれかとしか言えないが、**利用者が環境を直すには、
/// サーバが見つからないのか握手に失敗したのかまで要る**
/// (`rules/coding.md`「失敗を握りつぶして既定値へフォールバックしない」)。
#[derive(Debug)]
pub struct MeasuredPair {
    signals: Signals,
    semantics_error: Option<SemanticsError>,
}

impl MeasuredPair {
    /// 判定に渡すシグナル。
    pub fn signals(&self) -> &Signals {
        &self.signals
    }

    /// Stage 2 を尋ねられなかった理由。尋ねられた / そもそも尋ねなかったときは `None`。
    pub fn semantics_error(&self) -> Option<&SemanticsError> {
        self.semantics_error.as_ref()
    }
}

/// ペアを Stage 1 で測り、候補ペアなら Stage 2 を LSP に尋ねて重ねる。
///
/// `thresholds` は判定に当てる閾値（候補ペアと見なす構造類似度の下限もここが持つ）、
/// `declarations` は `dryguard.toml` のドメインの宣言、
/// `server` は起こす LSP サーバの指定（TypeScript なら [`ServerCommand::typescript`]）。
/// `pair` のパスは [`signals_of`] と同じ起点の条件を満たすものとする。
///
/// **候補ペアでなければサーバを起こさない。** 構造が似ていないペアの判定は Stage 2 で
/// 変わらないので、起動とインデックスの待ち時間だけが増える
/// （`docs/dryguard-plan.md`「候補ペアに対してだけ問い合わせる」）。
/// 尋ねなかったことは [`SemanticsUnavailable::NotACandidate`] として出る。
///
/// **サーバを使えなくても失敗にしない。** Stage 1 のシグナルだけで判定でき、
/// 届かなかったことはシグナルと [`MeasuredPair::semantics_error`] に出る
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
///
/// # Errors
///
/// どちらかのチャンクのファイルが、名前の違う 2 つの宣言に当たったとき
/// （サーバを起こす前に止める）。
pub fn measured_pair_of(
    pair: &ChunkPair,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    server: &ServerCommand,
) -> Result<MeasuredPair, AmbiguousDomain> {
    let distance_paths = [pair.chunk_a.path(), pair.chunk_b.path()];
    measured_pair_with(pair, distance_paths, thresholds, declarations, Some(server))
}

/// [`measured_pair_of`] と同じく測るが、サーバはペアの grammar で `servers` から引く。
/// モジュール距離はチャンクが持つパスから測る。
///
/// **対応するサーバが並びに無くても失敗にしない。** 尋ねずに
/// [`SemanticsUnavailable::NotAsked`] として出す（走査がサーバの無い言語を扱うのと同じ）。
///
/// # Errors
///
/// [`measured_pair_of`] と同じ。
pub fn measured_pair_with_language_servers(
    pair: &ChunkPair,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    servers: LanguageServers<'_>,
) -> Result<MeasuredPair, AmbiguousDomain> {
    let distance_paths = [pair.chunk_a.path(), pair.chunk_b.path()];
    measured_pair_with_distance_paths(pair, distance_paths, thresholds, declarations, servers)
}

/// [`measured_pair_with_language_servers`] と同じく測るが、モジュール距離は
/// `pair` と同じ順で並べた、起点の揃った `distance_paths` から測る。
/// チャンクや LSP には元のパスを使う。
///
/// # Errors
///
/// [`measured_pair_of`] と同じ。
pub fn measured_pair_with_distance_paths(
    pair: &ChunkPair,
    distance_paths: [&Path; 2],
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    servers: LanguageServers<'_>,
) -> Result<MeasuredPair, AmbiguousDomain> {
    let server = servers.server_for(pair.chunk_a.grammar());
    measured_pair_with(pair, distance_paths, thresholds, declarations, server)
}

fn measured_pair_with(
    pair: &ChunkPair,
    distance_paths: [&Path; 2],
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    server: Option<&ServerCommand>,
) -> Result<MeasuredPair, AmbiguousDomain> {
    let declared_a = declared_domain_of(pair.chunk_a.path(), declarations)?;
    let declared_b = declared_domain_of(pair.chunk_b.path(), declarations)?;
    let signals = declared_signals_of(
        (&pair.chunk_a, declared_a.as_ref()),
        (&pair.chunk_b, declared_b.as_ref()),
        distance_paths,
    );

    let supported = |server: &&ServerCommand| {
        server.supports(pair.chunk_a.grammar()) && server.supports(pair.chunk_b.grammar())
    };
    let asked = match server.filter(supported) {
        None => AskedSemantics::unavailable(SemanticsUnavailable::NotAsked, None),
        Some(server)
            if is_structurally_similar(
                signals.structural_similarity(),
                thresholds.structural_similarity(),
            ) =>
        {
            semantics_of(pair, declarations, server)
        }
        Some(_) => AskedSemantics::unavailable(SemanticsUnavailable::NotACandidate, None),
    };

    Ok(MeasuredPair {
        signals: signals
            .with_semantics(asked.type_signature_match, asked.caller_domain_overlap)
            .with_callee_domain_overlap(asked.callee_domain_overlap),
        semantics_error: asked.error,
    })
}

/// Stage 2 に尋ねた結果。
///
/// **途中で落ちても、そこまでに取れたシグナルは捨てない。** 捨てると、
/// 測れていた型シグネチャが「測れない」に化けて判定が変わる（ドメインが一致していて
/// 単一化できないペアが `REVIEW` から `EXTRACT-CANDIDATE` へ動く）。
///
/// 落ちた理由も一緒に持つ。シグナルの側は [`SemanticsUnavailable`] としか言えないが、
/// 利用者が環境を直すにはそれだけでは足りない。
#[derive(Debug)]
struct AskedSemantics {
    type_signature_match: TypeSignatureMatch,
    caller_domain_overlap: CallerDomainOverlap,
    callee_domain_overlap: CalleeDomainOverlap,
    error: Option<SemanticsError>,
}

/// 参照元を尋ねた結果。
///
/// **印の無い木では尋ねない。** 根をどれだけ広げても参照元は揃わないので
/// （[`crate::lsp::ServerCommand::project_markers`]）、往復のぶんだけ遅くなる。
#[derive(Debug)]
enum AskedCallerDomains {
    /// プロジェクトの印が無いので尋ねなかった。
    Unrooted {
        /// 探した印の名前。利用者が何を置けばよいかを出すのに運ぶ。
        markers: Vec<String>,
    },
    /// 印はあるが、サーバがその印のプロジェクトの一員として扱っていないので尋ねなかった。
    OutsideProject {
        /// 探した印の名前。範囲を直す相手を出すのに運ぶ。
        markers: Vec<String>,
    },
    /// サーバに所属を尋ねる手立てが無く、揃うか確かめられないので尋ねなかった。
    MembershipNotProvided,
    /// 所属を尋ねる往復が失敗したので尋ねなかった。
    ///
    /// **理由を持つのは同じファイルの 1 つ目だけ。** `ClientError` は複製できず、
    /// 集約も最初の 1 つしか使わない（[`ScanSemantics::into_error`]）。
    MembershipUnreachable(Option<ClientError>),
    /// 尋ねた。
    Answered(Result<CallerDomainsOutcome, ClientError>),
}

/// そのファイルがプロジェクトの一員かを確かめた結果。
///
/// **ファイル単位の性質なので、チャンクごとに尋ね直さない。** 1 つのファイルから N 個の
/// チャンクを切り出すと、同じ答えのために N 回往復することになる
/// （[`asked_paths_of`] が印を探す回数を 1 回に畳んでいるのと同じ形）。
enum AskedMembership {
    /// 参照元を尋ねてよい。
    ///
    /// **一員だと確かめられたときだけではない。** 所属が参照元の答えに効かないとき
    /// （印を見ないサーバ・references に答えないサーバ）も含む
    /// （`rules/architecture.md`「効かない材料が欠けたのは、取れたのと同じ扱いでよい」）。
    Askable,
    /// プロジェクトの印が無い。
    Unrooted {
        /// 探した印の名前。
        markers: Vec<String>,
    },
    /// 印はあるが、サーバは設定ファイルの範囲外として扱っている。
    OutsideProject {
        /// 探した印の名前。
        markers: Vec<String>,
    },
    /// サーバに尋ねる手立てが無い。
    NotProvided,
    /// 尋ねる往復が失敗した。理由は 1 つ目のチャンクが持ち出す。
    Unreachable(Option<ClientError>),
}

impl AskedMembership {
    /// そのファイルの所属を確かめる。
    ///
    /// `document` はサーバに開かせたファイル。印の有無は**そのファイルのパス**で見る
    /// （`document.path()` は開かせたときの絶対パスそのもの）。
    fn ask(session: &mut Session, root: &ProjectRoot, document: &SourceDocument) -> Self {
        // **references に答えないサーバには尋ねない。** 呼び出し元はどのみち取れないので、
        // 所属は答えに効かない。ここで尋ねると、`ReferencesNotProvided` と出すべき場面で
        // **所属のほうを理由に出す**（利用者が直す先を取り違える）。
        if !session.answers_references() {
            return Self::Askable;
        }

        // **印で範囲を決めないサーバにも尋ねない。** 根がそのまま範囲なので
        // （[`WorkspaceRoot::enclosing_project`]）、所属を尋ねられなくても
        // 参照元は揃う。ここで尋ねると、その口を持たないサーバで**今まで取れていた
        // 参照元を落とす**ことになる。
        if root.markers().is_empty() {
            return Self::Askable;
        }

        if !root.is_marked(document.path()) {
            return Self::Unrooted {
                markers: root.markers().to_vec(),
            };
        }

        // rust-analyzer / sourcekit-lsp / jdtls には tsserver の projectInfo が無い。印の下なら
        // ワークスペースの根を渡して参照元を尋ねられる（jdtls は 1.63.0 で実測）。
        if !session.needs_project_membership_query() {
            return Self::Askable;
        }

        match session.project_membership(document) {
            Err(cause) => Self::Unreachable(Some(cause)),
            Ok(ProjectMembershipOutcome::Configured { .. }) => Self::Askable,
            Ok(ProjectMembershipOutcome::Inferred) => Self::OutsideProject {
                markers: root.markers().to_vec(),
            },
            Ok(ProjectMembershipOutcome::NotSupported) => Self::NotProvided,
        }
    }
}

impl AskedCallerDomains {
    /// そのチャンクへ尋ねる。**そのファイルの所属が確かめられていなければ尋ねずに落とす。**
    ///
    /// `membership` は[そのファイルについて 1 度だけ確かめた結果](AskedMembership)。
    /// 往復の失敗を持ち出すので `&mut` で受ける（同じファイルの 2 つ目以降は理由を持たない）。
    ///
    /// **判断はファイルごと。** 走査全体で 1 つにまとめると、印の外のファイルが 1 つ
    /// 混じっただけで、両側とも印の下にあるペアまで参照元を落とす。
    fn ask(
        session: &mut Session,
        membership: &mut AskedMembership,
        document: &SourceDocument,
        position: SourcePosition,
        declarations: &DomainDeclarations,
        sources: &mut ReferenceSources,
    ) -> Self {
        match membership {
            AskedMembership::Unrooted { markers } => Self::Unrooted {
                markers: markers.clone(),
            },
            AskedMembership::OutsideProject { markers } => Self::OutsideProject {
                markers: markers.clone(),
            },
            // **確かめる術が無いことを、確かめた答えとして使わない。** 印の下にあっても
            // 範囲から外れていれば参照元は揃わないので、所属を尋ねられないサーバでは
            // 揃っているかを言えない（`rules/architecture.md`
            // 「取れなかったシグナルを既定値で埋めない」）。
            AskedMembership::NotProvided => Self::MembershipNotProvided,
            AskedMembership::Unreachable(cause) => Self::MembershipUnreachable(cause.take()),
            AskedMembership::Askable => Self::Answered(caller_domains_outcome_of(
                session,
                document,
                position,
                declarations,
                sources,
            )),
        }
    }

    /// 往復の失敗。尋ねていない / 成功したときは `None`。
    ///
    /// 取り出すのに自分を消費するのは、`ClientError` を複製できないため。
    fn into_error(self) -> Option<ClientError> {
        match self {
            Self::Unrooted { .. } | Self::OutsideProject { .. } | Self::MembershipNotProvided => {
                None
            }
            Self::MembershipUnreachable(cause) => cause,
            Self::Answered(outcome) => outcome.err(),
        }
    }
}

impl AskedSemantics {
    /// どのシグナルも取れていない形。
    ///
    /// **尋ねる前に止まったときだけこれになる。** そこまでは 1 つだけ取れることが
    /// ないので、それぞれに別々の理由を持たせない。
    fn unavailable(reason: SemanticsUnavailable, error: Option<SemanticsError>) -> Self {
        Self {
            type_signature_match: TypeSignatureMatch::Unavailable { reason },
            caller_domain_overlap: CallerDomainOverlap::Unavailable { reason },
            callee_domain_overlap: CalleeDomainOverlap::Unavailable { reason },
            error,
        }
    }

    /// 尋ねる前に止まった失敗から組み立てる。
    fn from_setup_failure(cause: SemanticsError) -> Self {
        Self::unavailable(unavailable_of(&cause), Some(cause))
    }
}

/// 失敗を、シグナルが持てる理由に直す。
///
/// **すべてを「LSP サーバを使えない」に畳まない。** 根を決められないのと
/// サーバが入っていないのとでは**利用者が直す先が違う**ので、
/// [`SemanticsError`] のバリアントを 1 対 1 で写す
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
fn unavailable_of(cause: &SemanticsError) -> SemanticsUnavailable {
    match cause {
        SemanticsError::Document(_) => SemanticsUnavailable::DocumentUnopenable,
        SemanticsError::Workspace(_) => SemanticsUnavailable::WorkspaceRootUndecidable,
        SemanticsError::Client(_) => SemanticsUnavailable::LspUnusable,
    }
}

/// サーバを起こし、2 つのチャンクぶんの Stage 2 のシグナルを尋ねて終わらせる。
///
/// 根は**候補ペアの 2 ファイル**から決め、そこから上へプロジェクトの印を探す
/// （[`WorkspaceRoot::enclosing_project`]）。共通の祖先のままにすると、
/// 根が印より下に来たときに**参照元が一部しか返らない**。
///
/// 尋ねる前に止まったときも失敗にしない。取れなかったことを持つ [`AskedSemantics`] を返す。
fn semantics_of(
    pair: &ChunkPair,
    declarations: &DomainDeclarations,
    server: &ServerCommand,
) -> AskedSemantics {
    let document_a = match document_of(&pair.chunk_a, &pair.source_a) {
        Ok(document) => document,
        Err(cause) => return AskedSemantics::from_setup_failure(cause),
    };
    let document_b = match document_of(&pair.chunk_b, &pair.source_b) {
        Ok(document) => document,
        Err(cause) => return AskedSemantics::from_setup_failure(cause),
    };
    let root = match WorkspaceRoot::enclosing_project(
        &[
            pair.chunk_a.path().to_path_buf(),
            pair.chunk_b.path().to_path_buf(),
        ],
        server.project_markers(),
    ) {
        Ok(root) => root,
        Err(cause) => {
            return AskedSemantics::from_setup_failure(SemanticsError::Workspace(cause));
        }
    };

    let client = match Client::start(server) {
        Ok(client) => client,
        Err(cause) => return AskedSemantics::from_setup_failure(SemanticsError::Client(cause)),
    };
    let mut session = match client.handshake(root.workspace_root()) {
        Ok(session) => session,
        Err(cause) => return AskedSemantics::from_setup_failure(SemanticsError::Client(cause)),
    };

    let asked = asked_semantics_of(
        &mut session,
        &root,
        (&pair.chunk_a, &document_a),
        (&pair.chunk_b, &document_b),
        declarations,
    );

    // **答えを受け取っていても、異常終了したサーバの答えは採らない。** 途中で
    // 落ちたサーバは読み込みを終えていないことがあり、参照元が欠けて返る。
    if let Err(cause) = session.shutdown() {
        return AskedSemantics::from_setup_failure(SemanticsError::Client(cause));
    }

    asked
}

/// 開かせた 2 つのドキュメントに、hover と references と callHierarchy を尋ねる。
///
/// hover を先に送るのは、**references が先の作業の落ち着きを待つ**ため
/// （順序を入れ替えると、読み込み中に計算された答えを受け取る。
/// `tests/semantics.rs` の `test_caller_domains_asked_after_a_type_signature_are_still_complete`）。
/// 型名の解決も hover と同じ側に置くので、references はその後。
///
/// **callHierarchy は最後に送る。** references と同じく落ち着いた答えだけを採る
/// （`lsp::Connection::callees`）ので、前の 2 つの順序は動かさずに後ろへ足す。
///
/// **hover の側の落ち着きは、この順序が担っているのではない。** hover 自身が
/// 落ち着くまで尋ね直す（`lsp::Connection::hover`）ので、並べ替えても綴りは変わらない。
///
/// **1 つが落ちても残りを尋ねる。** 途中で降りると、取れていたシグナルまで
/// 「測れない」に化ける（[`AskedSemantics`]）。
fn asked_semantics_of(
    session: &mut Session,
    root: &ProjectRoot,
    (chunk_a, document_a): (&Chunk, &SourceDocument),
    (chunk_b, document_b): (&Chunk, &SourceDocument),
    declarations: &DomainDeclarations,
) -> AskedSemantics {
    // 開かせられなければ 1 つも尋ねられないので、ここは降りてよい。
    if let Err(cause) = session.open_document(document_a) {
        return AskedSemantics::from_setup_failure(SemanticsError::Client(cause));
    }
    if let Err(cause) = session.open_document(document_b) {
        return AskedSemantics::from_setup_failure(SemanticsError::Client(cause));
    }

    let (Some(position_a), Some(position_b)) = (chunk_a.name_position(), chunk_b.name_position())
    else {
        // 名前が無ければ尋ねる位置が決まらない。**サーバの失敗ではない**ので、
        // 取れなかったシグナルとして返す
        return AskedSemantics {
            type_signature_match: TypeSignatureMatch::NoName,
            caller_domain_overlap: CallerDomainOverlap::NoName,
            callee_domain_overlap: CalleeDomainOverlap::NoName,
            error: None,
        };
    };

    // **型シグネチャを先に尋ねる。** 走査側と同じ順で、[`asked_semantics_of_outcomes`] が
    // 型シグネチャの失敗を先に採るのと揃える。所属を先に尋ねると、そこで接続が切れた
    // ときに**後から落ちた hover の失敗が報告される**。
    let mut declarations_cache = RustDeclarationCache::default();
    let mut swift_declarations_cache = SwiftDeclarationCache::default();
    let signature_a = resolved_type_signature_outcome_of(
        session,
        chunk_a,
        document_a,
        position_a,
        &mut declarations_cache,
        &mut swift_declarations_cache,
        &SourceTree::WorkTree,
    );
    let signature_b = resolved_type_signature_outcome_of(
        session,
        chunk_b,
        document_b,
        position_b,
        &mut declarations_cache,
        &mut swift_declarations_cache,
        &SourceTree::WorkTree,
    );

    // 所属はファイルごとに 1 度だけ確かめる（走査側と同じ形。[`AskedMembership`]）。
    let mut membership_a = AskedMembership::ask(session, root, document_a);
    let mut membership_b = AskedMembership::ask(session, root, document_b);

    let mut reference_sources = ReferenceSources::default();
    let callers_a = AskedCallerDomains::ask(
        session,
        &mut membership_a,
        document_a,
        position_a,
        declarations,
        &mut reference_sources,
    );
    let callers_b = AskedCallerDomains::ask(
        session,
        &mut membership_b,
        document_b,
        position_b,
        declarations,
        &mut reference_sources,
    );

    // **呼び出し先は所属で絞らない。** outgoingCalls はそのファイル自身の import を辿るので、
    // サーバがその場で組み立てたプロジェクトでも揃う（呼び出し元は逆向きなので揃わない）
    let callees_a = callee_domains_outcome_of(session, document_a, position_a, declarations);
    let callees_b = callee_domains_outcome_of(session, document_b, position_b, declarations);

    asked_semantics_of_outcomes(
        (signature_a, signature_b),
        (callers_a, callers_b),
        (callees_a, callees_b),
    )
}

/// そのチャンクの型シグネチャを、**書かれた型名を解決してから**尋ねる。
///
/// hover が返す綴りは書かれた型名のままで、型エイリアスは展開されない。
/// TypeScript は先に型名の宣言を辿って右辺を集め、綴りへ差し込んでから読む
/// （`semantics::resolved_type`）。**Rust は hover の後に宣言の場所とエイリアスの右辺を
/// 集める。** 順序は `semantics::type_signature::rust_type_signature_outcome_of` が
/// 中に持つ（読み込み前の definition は空を返すので、hover が落ち着くのを先に待つ）。
/// **Swift・Java も hover の後に definition で型名を辿る**（`swift_type_signature_outcome_of` /
/// `java_type_signature_outcome_of`）。
///
/// `declarations_cache` は同じセッションで尋ねるチャンクのあいだで共有する、Rust の
/// 宣言側の答え。**チャンクごとに作らない** — 答えはチャンクではなく宣言のファイルと
/// trait で決まる（`rules/architecture.md`「ファイル単位で決まる答えをチャンク単位で
/// 問い合わせない」）。`swift_declarations_cache` は同じ理由で共有する、Swift の
/// 型名の使用位置への definition / hover の答えと、`typealias` を開いた答え。
///
/// # Errors
///
/// 往復が失敗したとき。
fn resolved_type_signature_outcome_of(
    session: &mut Session,
    chunk: &Chunk,
    document: &SourceDocument,
    position: SourcePosition,
    declarations_cache: &mut RustDeclarationCache,
    swift_declarations_cache: &mut SwiftDeclarationCache,
    sources: &SourceTree,
) -> Result<TypeSignatureOutcome, ClientError> {
    // 網羅 `match` にする。「Rust でなければ TypeScript」と書くと、grammar を足したときに
    // その言語の綴りを TypeScript の系統で読みにいく
    match chunk.grammar() {
        Grammar::Rust => rust_type_signature_outcome_of(
            session,
            document,
            position,
            chunk.type_references(),
            chunk.rust_impl_header(),
            declarations_cache,
        ),
        Grammar::TypeScript | Grammar::Tsx => {
            let traced = traced_type_names_of(session, document, chunk.type_references())?;
            let unopened = unopened_declaring_documents_of(session, traced.declared(), sources)?;
            let traced = opened_type_names_of(session, traced.with_unopened(unopened))?;

            type_signature_outcome_of(
                session,
                document,
                position,
                chunk.annotated_positions(),
                chunk.overload_declarations(),
                &traced,
            )
        }
        Grammar::Swift => swift_type_signature_outcome_of(
            session,
            swift_declarations_cache,
            document,
            position,
            chunk.type_references(),
            chunk.swift_enclosing_type(),
        ),
        Grammar::Java => java_type_signature_outcome_of(
            session,
            document,
            position,
            chunk.type_references(),
            chunk.java_enclosing_type(),
        ),
    }
}

/// 型が宣言されているファイルを開かせて、開かせられなかった型名を返す。
///
/// **開かせないと宣言の綴りが返らない。** サーバは開かせていないファイルへの hover に
/// 綴りを持たない応答を返す（typescript-language-server 6.0.0 で実測）。
///
/// **どこで宣言されていても開かせる。** 依存の置き場で宣言されたエイリアス
/// （`lib.es5.d.ts` の `PropertyKey` など）も、書き下した綴りと比べる側から見れば
/// 開く価値は同じ。**開く相手を絞ると、絞った分だけ偽陰性が残る。**
///
/// **Why not（大きいファイルを避けて絞る）**: `Date` が解決される `lib.es5.d.ts` は
/// 約 1 MB あるが、**開かせても `compare` の実測は 1.120 秒で、開かせない場合と
/// 変わらなかった**。避ける理由になるコストが出ていない。
///
/// **Why not（ワークスペースの根の下だけを開かせる）**: 根は候補ペアの 2 ファイルから
/// 決まるので、**同じディレクトリにある 2 つを比べると根がそのディレクトリになる**。
/// 兄弟ディレクトリで宣言されたエイリアスが解決できず、この Issue が直したかった
/// 偽陰性がそのまま残る。
///
/// **読めなかったファイルの型名は、開けなかったものとして返す。** 飛ばして黙っていると、
/// 綴りのまま比べた結果を答えとして出すことになる（`rules/architecture.md`
/// 「取れなかったシグナルを既定値で埋めない」）。それを答えに出すかどうかは、
/// **その型名が比較に残る綴りに現れるか**で決まる（`semantics::type_signature`）。
///
/// # Errors
///
/// 開かせる要求の送信が失敗したとき。
fn unopened_declaring_documents_of(
    session: &mut Session,
    declarations: &[TypeDeclaration],
    sources: &SourceTree,
) -> Result<Vec<UnopenedTypeName>, ClientError> {
    let mut unopened = Vec::new();

    for declaration in declarations {
        let path = declaration.site().path();

        // 読めないのと `file:` URI にできないのは、どちらも「そのファイルを
        // 開かせられなかった」。直す先が同じなので分けない。
        let opened = sources
            .semantic_source_of(path)
            .ok()
            .and_then(|text| SourceDocument::new(path, text).ok());

        let Some(document) = opened else {
            unopened.push(UnopenedTypeName::new(
                declaration.name().to_owned(),
                UnopenedReason::UnreadableDeclaringDocument,
            ));
            continue;
        };

        session.open_document(&document)?;
    }

    Ok(unopened)
}

/// 問い合わせの結果を、シグナルと落ちた理由にまとめる。
///
/// 引数はどれも 2 つのチャンクの組で、尋ねた順（型シグネチャ → 参照元 → 呼び出し先）に並ぶ。
///
/// **落ちた側だけを「測れない」にする。** hover が答えていて references だけが
/// 落ちた場合に両方を捨てると、比べ終わっていた型シグネチャまで失われる。
fn asked_semantics_of_outcomes(
    (signature_a, signature_b): (
        Result<TypeSignatureOutcome, ClientError>,
        Result<TypeSignatureOutcome, ClientError>,
    ),
    (callers_a, callers_b): (AskedCallerDomains, AskedCallerDomains),
    (callees_a, callees_b): (
        Result<CalleeDomainsOutcome, ClientError>,
        Result<CalleeDomainsOutcome, ClientError>,
    ),
) -> AskedSemantics {
    let type_signature_match = asked_type_signature_match_of(&signature_a, &signature_b);
    let caller_domain_overlap = asked_caller_domain_overlap_of(&callers_a, &callers_b);
    let callee_domain_overlap = asked_callee_domain_overlap_of(&callees_a, &callees_b);

    AskedSemantics {
        type_signature_match,
        caller_domain_overlap,
        callee_domain_overlap,
        // 先に落ちたほうを出す。後の失敗で上書きすると、何が起きたのかが入れ替わる。
        error: signature_a
            .err()
            .or_else(|| signature_b.err())
            .or_else(|| callers_a.into_error())
            .or_else(|| callers_b.into_error())
            .or_else(|| callees_a.err())
            .or_else(|| callees_b.err())
            .map(SemanticsError::Client),
    }
}

/// 型シグネチャを尋ねた結果から、単一化できるかのシグナルにする。
fn asked_type_signature_match_of(
    signature_a: &Result<TypeSignatureOutcome, ClientError>,
    signature_b: &Result<TypeSignatureOutcome, ClientError>,
) -> TypeSignatureMatch {
    let (Ok(signature_a), Ok(signature_b)) = (signature_a, signature_b) else {
        return TypeSignatureMatch::Unavailable {
            reason: SemanticsUnavailable::LspUnusable,
        };
    };

    type_signature_match_of(signature_a, signature_b)
}

/// 参照元を尋ねた結果から、呼び出し元ドメインの重なりのシグナルにする。
///
/// **尋ねていない側があれば、その理由を出す。** 揃っているか確かめられない
/// 参照元で重なりを計算すると、確かめられなかったことを答えとして出すことになる
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
///
/// **印が無い側を先に採る。** 片方が印を持たず片方が範囲外のとき、利用者がまずするのは
/// 印を置くことで、範囲を直すのはその後になる。
fn asked_caller_domain_overlap_of(
    callers_a: &AskedCallerDomains,
    callers_b: &AskedCallerDomains,
) -> CallerDomainOverlap {
    match (callers_a, callers_b) {
        (AskedCallerDomains::Unrooted { markers }, _)
        | (_, AskedCallerDomains::Unrooted { markers }) => CallerDomainOverlap::ProjectUnrooted {
            markers: markers.clone(),
        },
        (AskedCallerDomains::OutsideProject { markers }, _)
        | (_, AskedCallerDomains::OutsideProject { markers }) => {
            CallerDomainOverlap::OutsideProject {
                markers: markers.clone(),
            }
        }
        (AskedCallerDomains::MembershipNotProvided, _)
        | (_, AskedCallerDomains::MembershipNotProvided) => {
            CallerDomainOverlap::ProjectMembershipNotProvided
        }
        (AskedCallerDomains::MembershipUnreachable(_), _)
        | (_, AskedCallerDomains::MembershipUnreachable(_)) => CallerDomainOverlap::Unavailable {
            reason: SemanticsUnavailable::LspUnusable,
        },
        (AskedCallerDomains::Answered(callers_a), AskedCallerDomains::Answered(callers_b)) => {
            let (Ok(callers_a), Ok(callers_b)) = (callers_a, callers_b) else {
                return CallerDomainOverlap::Unavailable {
                    reason: SemanticsUnavailable::LspUnusable,
                };
            };

            caller_domain_overlap_of(callers_a, callers_b)
        }
    }
}

/// 呼び出し先を尋ねた結果から、呼び出し先ドメインの重なりのシグナルにする。
fn asked_callee_domain_overlap_of(
    callees_a: &Result<CalleeDomainsOutcome, ClientError>,
    callees_b: &Result<CalleeDomainsOutcome, ClientError>,
) -> CalleeDomainOverlap {
    let (Ok(callees_a), Ok(callees_b)) = (callees_a, callees_b) else {
        return CalleeDomainOverlap::Unavailable {
            reason: SemanticsUnavailable::LspUnusable,
        };
    };

    callee_domain_overlap_of(callees_a, callees_b)
}

/// そのチャンクのファイルを、サーバに開かせる形にする。
///
/// `source` は**そのチャンクを切り出したときに読んだ中身**（[`ChunkPair`] が持つ）。
/// チャンクの範囲だけでは足りない。**サーバは位置を行と列で受け取る**ので、
/// ファイル全体と同じ中身を見せていないと別の場所を指すことになる。
///
/// # Errors
///
/// 開かせる形にできないとき。
fn document_of(chunk: &Chunk, source: &str) -> Result<SourceDocument, SemanticsError> {
    SourceDocument::new(chunk.path(), source.to_owned()).map_err(SemanticsError::Document)
}

/// 両側の型シグネチャから、単一化できるかのシグナルにする。
///
/// **片方でも正規化できていなければ「単一化不能」にしない。** 比べていないので、
/// 取れなかった理由をそのまま出す（2 つとも取れていなければ、上の枝の理由）。
///
/// **並びの軸は「環境を直しても変わらない理由を先に出す」。** 綴りを読む側が無いのは
/// 言語で決まるので先頭に置く。綴りが場所に依存するのはチャンクの形そのものなので、
/// 往復と読み取りについての理由（サーバを替える・ファイルを読めるようにすれば変わりうる）
/// より先に置く (`rules/architecture.md`「理由は落とさない」)。
///
/// **[`TypeSignatureOutcome::UntracedTypeName`] も形の理由だが、末尾に置いたままにしてある。**
/// 動かすとこの関数が今出している理由が変わるので、そこだけ別の変更で見る。
fn type_signature_match_of(
    signature_a: &TypeSignatureOutcome,
    signature_b: &TypeSignatureOutcome,
) -> TypeSignatureMatch {
    match (signature_a, signature_b) {
        (
            TypeSignatureOutcome::Normalized(normalized_a),
            TypeSignatureOutcome::Normalized(normalized_b),
        ) => unifiable_match_of(normalized_a.is_unifiable_with(normalized_b)),
        // **読む側が無いことを、サーバの答えに由来する理由より先に出す。** チャンクの形で
        // 決まる答えなので、サーバを替えても変わらない。後ろに置くと、直せない相手の案内が出る
        (TypeSignatureOutcome::NoSignatureReader, _)
        | (_, TypeSignatureOutcome::NoSignatureReader) => TypeSignatureMatch::NoSignatureReader,
        (TypeSignatureOutcome::SiteDependentSpelling, _)
        | (_, TypeSignatureOutcome::SiteDependentSpelling) => {
            TypeSignatureMatch::SiteDependentSpelling
        }
        // **落ち着かなかったほうを、往復と読み取りの理由より先に出す。** 残りの理由は
        // どれも**サーバが落ち着いた上での答え**（型が無い・読めない・提供していない）なので、
        // 後ろに置くと「待てば変わる」側の案内が、待っても変わらない側の文に覆われる
        (TypeSignatureOutcome::ServerStillWorking, _)
        | (_, TypeSignatureOutcome::ServerStillWorking) => TypeSignatureMatch::ServerStillWorking,
        (TypeSignatureOutcome::NoTypeThere, _) | (_, TypeSignatureOutcome::NoTypeThere) => {
            TypeSignatureMatch::NoTypeThere
        }
        (TypeSignatureOutcome::UnreadableHover, _) | (_, TypeSignatureOutcome::UnreadableHover) => {
            TypeSignatureMatch::UnreadableHover
        }
        (TypeSignatureOutcome::OverloadSetMiscounted { counted, found }, _)
        | (_, TypeSignatureOutcome::OverloadSetMiscounted { counted, found }) => {
            TypeSignatureMatch::OverloadSetMiscounted {
                counted: *counted,
                found: *found,
            }
        }
        (TypeSignatureOutcome::UnreadableSignature, _)
        | (_, TypeSignatureOutcome::UnreadableSignature) => TypeSignatureMatch::UnreadableSignature,
        (TypeSignatureOutcome::HoverNotProvided, _)
        | (_, TypeSignatureOutcome::HoverNotProvided) => TypeSignatureMatch::HoverNotProvided,
        (TypeSignatureOutcome::UnopenedTypeName { reason }, _)
        | (_, TypeSignatureOutcome::UnopenedTypeName { reason }) => {
            TypeSignatureMatch::UnopenedTypeName { reason: *reason }
        }
        // **確かめてある理由を先に出す。** 注釈が省かれているのは構文木から確かめてあるので、
        // 記録が無いだけのほうで覆うと、確かめてある原因に「区別できない」という文が出る。
        // **理由をパターンで先に掴む。** 受け取った順に任せると、下の or パターンが
        // 左側を掴むので、`compare` の引数を入れ替えただけで案内が変わる
        (
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation,
            },
            _,
        )
        | (
            _,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation,
            },
        ) => TypeSignatureMatch::UntracedTypeName {
            reason: UntracedReason::OmittedTypeAnnotation,
        },
        // **記録が無いほうを、揃わなかったほうより先に出す。** 並びは 1 本の綴りを読む側
        // （`semantics::type_signature` の `single_outcome_of`）と揃える。2 箇所で違う順に
        // すると、同じ 2 つの理由が「1 本の中で重なったか」で違う案内になる
        (
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
            _,
        )
        | (
            _,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
        ) => TypeSignatureMatch::UntracedTypeName {
            reason: UntracedReason::NoTracedRecord,
        },
        (TypeSignatureOutcome::UntracedTypeName { reason }, _)
        | (_, TypeSignatureOutcome::UntracedTypeName { reason }) => {
            TypeSignatureMatch::UntracedTypeName { reason: *reason }
        }
    }
}

/// 単一化できたかどうかを、シグナルのバリアントにする。
fn unifiable_match_of(unifiable: bool) -> TypeSignatureMatch {
    if unifiable {
        return TypeSignatureMatch::Unifiable;
    }
    TypeSignatureMatch::NotUnifiable
}

/// 両側の呼び出し元から、ドメインの重なりのシグナルにする。
///
/// **片方でも取れていなければ 0.00 にしない。** 重なりが無いのと材料が無いのは
/// 別の話で、同じ値にすると判定も読者も区別できない。
///
/// **宣言が食い違ったほうを先に出す。** 直す先が `dryguard.toml` で、サーバや対象の
/// コードを直しても変わらない（[`callee_domain_overlap_of`] と同じ軸）。
fn caller_domain_overlap_of(
    callers_a: &CallerDomainsOutcome,
    callers_b: &CallerDomainsOutcome,
) -> CallerDomainOverlap {
    match (callers_a, callers_b) {
        (CallerDomainsOutcome::Counted(counted_a), CallerDomainsOutcome::Counted(counted_b)) => {
            CallerDomainOverlap::Measured(MeasuredCallerDomains::new(
                counted_a.clone(),
                counted_b.clone(),
            ))
        }
        (CallerDomainsOutcome::AmbiguousDomain(ambiguous), _)
        | (_, CallerDomainsOutcome::AmbiguousDomain(ambiguous)) => {
            CallerDomainOverlap::AmbiguousDomain(ambiguous.clone())
        }
        (CallerDomainsOutcome::UnclassifiedReference(cause), _)
        | (_, CallerDomainsOutcome::UnclassifiedReference(cause)) => {
            CallerDomainOverlap::UnclassifiedReference(cause.clone())
        }
        (CallerDomainsOutcome::NoReferences, _) | (_, CallerDomainsOutcome::NoReferences) => {
            CallerDomainOverlap::NoReferences
        }
        (CallerDomainsOutcome::UnreadableReferences, _)
        | (_, CallerDomainsOutcome::UnreadableReferences) => {
            CallerDomainOverlap::UnreadableReferences
        }
        (CallerDomainsOutcome::ServerStillWorking, _)
        | (_, CallerDomainsOutcome::ServerStillWorking) => CallerDomainOverlap::ServerStillWorking,
        (CallerDomainsOutcome::ReferencesNotProvided, _)
        | (_, CallerDomainsOutcome::ReferencesNotProvided) => {
            CallerDomainOverlap::ReferencesNotProvided
        }
    }
}

/// 両側の呼び出し先から、ドメインの重なりのシグナルにする。
///
/// **片方でも取れていなければ 0.00 にしない**のは [`caller_domain_overlap_of`] と同じ理由。
///
/// **並びの軸は [`type_signature_match_of`] と同じく「環境を直しても変わらない理由を先に
/// 出す」。** 何も呼んでいない・依存パッケージしか呼んでいないのはチャンクの形そのもので、
/// 待つ・サーバを替えると変わりうる理由より先に置く。
fn callee_domain_overlap_of(
    callees_a: &CalleeDomainsOutcome,
    callees_b: &CalleeDomainsOutcome,
) -> CalleeDomainOverlap {
    match (callees_a, callees_b) {
        (CalleeDomainsOutcome::Counted(counted_a), CalleeDomainsOutcome::Counted(counted_b)) => {
            CalleeDomainOverlap::Measured(MeasuredCalleeDomains::new(
                counted_a.clone(),
                counted_b.clone(),
            ))
        }
        (CalleeDomainsOutcome::AmbiguousDomain(ambiguous), _)
        | (_, CalleeDomainsOutcome::AmbiguousDomain(ambiguous)) => {
            CalleeDomainOverlap::AmbiguousDomain(ambiguous.clone())
        }
        (CalleeDomainsOutcome::NoCallees, _) | (_, CalleeDomainsOutcome::NoCallees) => {
            CalleeDomainOverlap::NoCallees
        }
        (CalleeDomainsOutcome::OnlyExternalCallees, _)
        | (_, CalleeDomainsOutcome::OnlyExternalCallees) => {
            CalleeDomainOverlap::OnlyExternalCallees
        }
        (CalleeDomainsOutcome::ServerStillWorking, _)
        | (_, CalleeDomainsOutcome::ServerStillWorking) => CalleeDomainOverlap::ServerStillWorking,
        (CalleeDomainsOutcome::NoCallHierarchyItem, _)
        | (_, CalleeDomainsOutcome::NoCallHierarchyItem) => {
            CalleeDomainOverlap::NoCallHierarchyItem
        }
        (CalleeDomainsOutcome::SeveralCallHierarchyItems { count }, _)
        | (_, CalleeDomainsOutcome::SeveralCallHierarchyItems { count }) => {
            CalleeDomainOverlap::SeveralCallHierarchyItems { count: *count }
        }
        (CalleeDomainsOutcome::UnreadableCallees, _)
        | (_, CalleeDomainsOutcome::UnreadableCallees) => CalleeDomainOverlap::UnreadableCallees,
        (CalleeDomainsOutcome::CallHierarchyNotProvided, _)
        | (_, CalleeDomainsOutcome::CallHierarchyNotProvided) => {
            CalleeDomainOverlap::CallHierarchyNotProvided
        }
    }
}

/// Stage 2 を尋ねられなかった理由。
///
/// **1 つにまとめない。** サーバが入っていないのと、根を決められないのとで
/// **利用者が直す先が違う**
/// (`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」)。
/// `classification::signal::SemanticsUnavailable` のバリアントと 1 対 1 で対応する。
#[derive(Debug)]
pub enum SemanticsError {
    /// サーバに開かせる形にできなかった。
    Document(DocumentError),
    /// ワークスペースの根を決められなかった。
    Workspace(WorkspaceError),
    /// サーバとのやりとりが失敗した。
    Client(ClientError),
}

impl fmt::Display for SemanticsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document(cause) => write!(formatter, "{cause}"),
            Self::Workspace(cause) => write!(formatter, "{cause}"),
            Self::Client(cause) => write!(formatter, "{cause}"),
        }
    }
}

impl Error for SemanticsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Document(cause) => Some(cause),
            Self::Workspace(cause) => Some(cause),
            Self::Client(cause) => Some(cause),
        }
    }
}

/// コードベース全体を走査して、候補ペアを判定する。
///
/// `root` は走査を始めるディレクトリ、`thresholds` は判定に当てる閾値
/// （候補ペアとして拾う構造類似度の下限もここが持つ）、`declarations` は `dryguard.toml` の
/// ドメインの宣言、`server` は起こす LSP サーバの指定。
///
/// 読めなかったファイルと切り出せなかった関数は、走査を止めずに結果へ残す。
/// **1 ファイルのために全体を落とすと、他のペアの判定まで失われる**。
///
/// **候補ペアが 1 組も無ければサーバを起こさない**（`scan_semantics_of`）。
/// サーバを使えなくても失敗にしないのは [`measured_pair_of`] と同じで、
/// 届かなかったことはシグナルと [`Scan::semantics_error`] に出る。
///
/// # Errors
///
/// `root` がディレクトリでない / 途中のディレクトリを読めないとき、
/// 走査対象のファイルが名前の違う 2 つの宣言に当たったとき（[`ScanError`]）。
pub fn scan_of(
    root: &Path,
    test_functions: TestFunctions,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    server: &ServerCommand,
) -> Result<Scan, ScanError> {
    scan_of_language(
        root,
        SourceLanguage::TypeScript,
        test_functions,
        thresholds,
        declarations,
        server,
    )
}

/// 指定した言語のソースを走査する。渡したサーバが対応する言語だけに尋ねる。
/// 混在走査で言語ごとのサーバへ尋ねる場合は [`scan_with_language_servers`] を使う。
///
/// # Errors
///
/// [`scan_of`] と同じ。
pub fn scan_of_language(
    root: &Path,
    language: SourceLanguage,
    test_functions: TestFunctions,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    server: &ServerCommand,
) -> Result<Scan, ScanError> {
    scan_with_servers(
        root,
        language,
        test_functions,
        thresholds,
        declarations,
        LanguageServers::new(std::slice::from_ref(server)),
        ScanScope::Whole,
    )
}

/// 混在したコードベースを、言語ごとに対応する LSP サーバで走査する。
///
/// # Errors
///
/// [`scan_of`] と同じ。
pub fn scan_with_language_servers(
    root: &Path,
    language: SourceLanguage,
    test_functions: TestFunctions,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    servers: LanguageServers<'_>,
) -> Result<Scan, ScanError> {
    scan_with_servers(
        root,
        language,
        test_functions,
        thresholds,
        declarations,
        servers,
        ScanScope::Whole,
    )
}

/// `root` の下で `sides` の差分が変えたチャンクを起点に、コードベース全体から候補ペアを探す。
///
/// **比べるのは、少なくとも片方が変更を含むチャンクの組だけ。** 相手は変わっていない
/// チャンクも含めた全体なので、変えた関数が既存のコードと重複していないかが分かる
/// （変更分どうしだけでは、既存のコードとの重複を見落とす）。
///
/// 返す [`Scan`] は [`Scan::changed_chunk_count`] を持つ。比べた数・候補ペアの数は、
/// 変更を含む組だけを数えた数になる。
///
/// **index と比べる（[`DiffTarget::Index`]）ときは、比べる相手も含めて全部 index の版から
/// 切り出す。** 未追跡のファイルは入らず、作業ツリーから消しただけのファイルは入る。
/// 走査対象の宣言・参照元も同じ版を使う。作業ツリーと異なる対象ソースは候補外でも
/// 先に開かせる。プロジェクトの印やサーバ自身のビルドは作業ツリーに依存する。
///
/// # Errors
///
/// 差分を取れないとき・index を読めないとき（[`CheckError::Diff`]）、
/// 走査を始められないとき（[`CheckError::Scan`]）。
pub fn check_with_language_servers(
    root: &Path,
    sides: &DiffSides,
    language: SourceLanguage,
    test_functions: TestFunctions,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    servers: LanguageServers<'_>,
) -> Result<Scan, CheckError> {
    let changed = ChangedLines::of(root, sides).map_err(CheckError::Diff)?;
    let sources = match sides.target() {
        DiffTarget::WorkTree => SourceTree::WorkTree,
        DiffTarget::Index => {
            let index = IndexSources::of(root, language).map_err(CheckError::Diff)?;
            let absolute_root = crate::lsp::uri::absolute_path_of(root).map_err(|cause| {
                CheckError::Scan(ScanError::Codebase(CodebaseError::DirectoryUnreadable {
                    directory: root.to_owned(),
                    cause,
                }))
            })?;
            SourceTree::Index {
                index: Arc::new(index),
                root: root.to_owned(),
                absolute_root,
            }
        }
    };

    scan_with_servers(
        root,
        language,
        test_functions,
        thresholds,
        declarations,
        servers,
        ScanScope::Changes {
            changed: &changed,
            sources: &sources,
        },
    )
    .map_err(CheckError::Scan)
}

/// 言語ごとに起こす LSP サーバの並び。
///
/// **grammar からサーバを引く。** 言語ごとのフィールドで持つと、言語を足すたびに
/// この型と、サーバを探して意味情報を配る側（`scan_of_chunks`）の両方を触ることになる。
///
/// Why not（`BTreeMap<Grammar, &ServerCommand>`）: TS と TSX が同じサーバを指すので
/// 同じ言語を 2 つのキーで登録することになり、`.tsx` だけ登録し忘れてもコンパイルが通る。
#[derive(Debug, Clone, Copy)]
pub struct LanguageServers<'a>(&'a [ServerCommand]);

impl<'a> LanguageServers<'a> {
    /// `servers` を並びの順に引く。同じ grammar に対応するサーバが 2 つあれば先のほうを使う。
    pub fn new(servers: &'a [ServerCommand]) -> Self {
        Self(servers)
    }

    /// `grammar` のチャンクへ尋ねるサーバ。並びの中で最初に対応するもの。
    /// 対応するサーバが並びに無ければ `None`。
    fn server_for(self, grammar: Grammar) -> Option<&'a ServerCommand> {
        self.position_for(grammar).map(|position| &self.0[position])
    }

    /// 並びの中での `grammar` のサーバの位置。対応するサーバが並びに無ければ `None`。
    fn position_for(self, grammar: Grammar) -> Option<usize> {
        self.0.iter().position(|server| server.supports(grammar))
    }
}

/// 比べる起点にするチャンクの範囲と、チャンクを切り出す版。
#[derive(Clone, Copy)]
enum ScanScope<'a> {
    /// 作業ツリーのすべてのチャンク（`scan`）。
    Whole,
    /// 変わった行を含むチャンクだけ（`check --diff`）。
    Changes {
        changed: &'a ChangedLines,
        /// 変わった行の行番号が指す版。チャンクもここから切り出す。
        sources: &'a SourceTree,
    },
}

impl<'a> ScanScope<'a> {
    /// そのチャンクが比べる起点になるか。
    fn targets(self, chunk: &Chunk) -> bool {
        match self {
            Self::Whole => true,
            Self::Changes { changed, .. } => changed.touches(chunk.path(), chunk.lines()),
        }
    }

    fn sources(self) -> &'a SourceTree {
        match self {
            Self::Whole => &SourceTree::WorkTree,
            Self::Changes { sources, .. } => sources,
        }
    }
}

fn scan_with_servers(
    root: &Path,
    language: SourceLanguage,
    test_functions: TestFunctions,
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    servers: LanguageServers<'_>,
    scope: ScanScope<'_>,
) -> Result<Scan, ScanError> {
    let tree = scope.sources();
    let paths = tree.paths_of(root, language).map_err(ScanError::Codebase)?;
    let file_count = paths.len();
    // **比べ始める前に全部確かめる。** 読めなかったファイルのように飛ばして続けると、
    // 宣言の食い違いに気づかないまま、そのファイルの無い判定が出る
    let declared: Vec<Option<DomainName>> = paths
        .iter()
        .map(|path| declared_domain_of(path, declarations))
        .collect::<Result<_, _>>()
        .map_err(ScanError::AmbiguousDomain)?;

    let chunked_files = chunk_files(&paths, tree, test_functions);

    let mut chunks: Vec<ScannedChunk> = Vec::new();
    let mut skipped_files = Vec::new();
    let mut unchunkable = Vec::new();
    let mut ambiguous_chunk_starts = BTreeMap::new();
    let mut excluded_test_function_count = 0;
    let mut undersized_chunk_count = 0;

    for ((path, chunked_file), declared) in paths.iter().zip(chunked_files).zip(declared) {
        let chunked_file = match chunked_file {
            Ok(chunked_file) => chunked_file,
            Err(skipped) => {
                skipped_files.push(skipped);
                continue;
            }
        };

        excluded_test_function_count += chunked_file.chunks.excluded_test_function_count();
        unchunkable.extend(
            chunked_file
                .chunks
                .unparsable_starts()
                .iter()
                .map(|start| Location::new(path.clone(), *start)),
        );
        if matches!(scope, ScanScope::Changes { .. }) {
            let ambiguous = ambiguous_starts_of(&chunked_file.chunks);
            if !ambiguous.is_empty() {
                ambiguous_chunk_starts.insert(path.clone(), ambiguous);
            }
        }
        // 小さすぎるチャンクはチャンクではあるが、候補列挙に入れない。`compare` は
        // 位置を名指しするのでここを通らず、小さくても比べる
        let (undersized, comparable): (Vec<&Chunk>, Vec<&Chunk>) = chunked_file
            .chunks
            .chunks()
            .iter()
            .partition(|chunk| chunk.is_undersized());
        undersized_chunk_count += undersized.len();
        chunks.extend(comparable.into_iter().cloned().map(|chunk| ScannedChunk {
            targeted: scope.targets(&chunk),
            chunk,
            source: Arc::clone(&chunked_file.source),
            declared: declared.clone(),
        }));
    }

    let changed_chunk_count = match scope {
        ScanScope::Whole => None,
        ScanScope::Changes { .. } => Some(chunks.iter().filter(|scanned| scanned.targeted).count()),
    };
    Ok(scan_of_chunks(
        &chunks,
        thresholds,
        declarations,
        servers,
        tree,
        ScanInputs {
            file_count,
            skipped_files,
            unchunkable,
            ambiguous_chunk_starts,
            excluded_test_function_count,
            undersized_chunk_count,
            changed_chunk_count,
        },
    ))
}

/// 1 つのファイルから切り出したチャンクと、その元になったファイルの中身。
struct ChunkedFile {
    chunks: FileChunks,
    source: Arc<str>,
}

/// 差分・サイズ・類似度で絞る前に、複数の関数を指しうる開始行を集める。
/// 切り出せなかった関数の位置も、同じ行の別関数と区別できない場合は数える。
fn ambiguous_starts_of(chunks: &FileChunks) -> BTreeSet<LineNumber> {
    let mut seen = HashSet::new();
    chunks
        .chunks()
        .iter()
        .map(|chunk| chunk.lines().start())
        .chain(chunks.unparsable_starts().iter().copied())
        .filter(|start| !seen.insert(*start))
        .collect()
}

struct PreparedFile {
    chunks: PreparedChunks,
    declarations: SwiftTestClasses,
    manifest_targets: Vec<SwiftTestTarget>,
}

/// 他ファイルの型宣言を待つ場合も、保持するのは初回に読んだソースだけ。構文木はワーカー内で解放する。
enum PreparedChunks {
    Chunked(ChunkedFile),
    SwiftExtensionSource(String),
}

/// 走査で切り出したチャンク 1 つと、それを切り出したファイルの中身。
///
/// **中身まで持つ**理由は [`ChunkPair`] と同じで、Stage 2 が Stage 1 と同じ版を
/// サーバへ見せるため。候補ペアが決まるのは全ファイルを比べ終わった後なので、
/// **走査の間ずっと持ち続ける**ことになる。
///
/// 中身はファイル 1 つにつき 1 本を共有する。チャンクごとに複製すると、
/// 1 ファイルから N 個切り出したときに同じ中身が N 本残る。
struct ScannedChunk {
    chunk: Chunk,
    source: Arc<str>,
    /// そのチャンクのファイルが当たった `dryguard.toml` の宣言。
    ///
    /// **ファイルごとに 1 度だけ引く**（`rules/architecture.md`「ファイル単位で決まる答えを
    /// チャンク単位で問い合わせない」）。ペアごとに引くと、同じ照合をチャンクの組の数だけ繰り返す。
    declared: Option<DomainName>,
    /// 比べる起点になるか。`scan` ではすべて、`check --diff` では変わった行を含むものだけ。
    ///
    /// **ペアはどちらかが起点なら比べる。** 両側とも起点でない組は、類似度を測る前に飛ばす。
    targeted: bool,
}

/// ファイルごとの読み込み・パース・切り出しを並列で回し、走査対象のパス順で返す。
fn chunk_files(
    paths: &[PathBuf],
    tree: &SourceTree,
    test_functions: TestFunctions,
) -> Vec<Result<ChunkedFile, SkippedFile>> {
    let mut prepared: Vec<_> = paths
        .par_iter()
        .map(|path| prepare_file(path, tree, test_functions))
        .collect();

    let mut packages = SwiftTestPackages::default();
    for (path, file) in paths.iter().zip(&mut prepared) {
        if test_functions == TestFunctions::Excluded && is_swift_manifest(path) {
            let layout = file
                .as_mut()
                .map(|file| std::mem::take(&mut file.manifest_targets))
                .unwrap_or_default();
            packages.record_manifest(path, layout);
        }
    }
    let targets: Vec<_> = paths.iter().map(|path| packages.target_of(path)).collect();
    let mut target_declarations: BTreeMap<SwiftTestTargetId<'_>, SwiftTestClasses> =
        BTreeMap::new();
    for (target, file) in targets.iter().zip(&mut prepared) {
        if let (Some(target), Ok(file)) = (target, file) {
            target_declarations
                .entry(*target)
                .or_default()
                .merge(std::mem::take(&mut file.declarations));
        }
    }

    paths
        .par_iter()
        .zip(prepared)
        .zip(targets)
        .map(|((path, file), target)| {
            let file = file?;
            match file.chunks {
                PreparedChunks::Chunked(file) => Ok(file),
                PreparedChunks::SwiftExtensionSource(source) => {
                    let syntax = scan_syntax_of(path, &source, Grammar::Swift)?;
                    let declarations = target
                        .and_then(|target| target_declarations.get(&target))
                        .unwrap_or(&file.declarations);
                    let chunks = FileChunks::from_tree_with_test_classes(
                        &syntax,
                        path,
                        test_functions,
                        declarations,
                    );
                    Ok(ChunkedFile {
                        chunks,
                        source: Arc::from(source),
                    })
                }
            }
        })
        .collect()
}

fn is_swift_manifest(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == MANIFEST_FILE_NAME || is_versioned_manifest_name(name))
}

/// ファイルを読み、Swift の型宣言を集める必要がなければその場でチャンクまで切り出す。
///
/// `path` は `tree` が集めたファイル。中身も `tree` から読む。
///
/// 読んだ中身も一緒に返す。**Stage 2 で読み直さない**ため
/// （読み直すと、間で編集されたときに構造のシグナルと意味のシグナルが別の版から出る。
/// [`ScannedChunk`]）。
///
/// # Errors
///
/// 拡張子から grammar を選べない / ファイルを読めない / 構文木にできないとき。
/// **飛ばす理由をそのまま返す**ので、呼び出し側は 1 ファイルのために走査を止めずに済む。
fn prepare_file(
    path: &Path,
    tree: &SourceTree,
    test_functions: TestFunctions,
) -> Result<PreparedFile, SkippedFile> {
    let grammar = Grammar::of_path(path).ok_or_else(|| SkippedFile::UnreadableExtension {
        path: path.to_path_buf(),
    })?;

    let source = tree
        .source_of(path)
        .map_err(|cause| SkippedFile::SourceUnreadable {
            path: path.to_path_buf(),
            cause,
        })?;

    let syntax = scan_syntax_of(path, &source, grammar)?;
    let mut declarations = SwiftTestClasses::default();
    let mut manifest_targets = Vec::new();
    if grammar == Grammar::Swift && test_functions == TestFunctions::Excluded {
        if let Some(directory) = path.parent().filter(|_| is_swift_manifest(path)) {
            manifest_targets = SwiftTestTarget::from_tree(&syntax, directory);
        }
        declarations.record_declarations_in(&syntax, path);
        if has_xctest_extension_candidates(&syntax) {
            return Ok(PreparedFile {
                chunks: PreparedChunks::SwiftExtensionSource(source),
                declarations,
                manifest_targets,
            });
        }
    }

    let chunks =
        FileChunks::from_tree_with_test_classes(&syntax, path, test_functions, &declarations);
    Ok(PreparedFile {
        chunks: PreparedChunks::Chunked(ChunkedFile {
            chunks,
            source: Arc::from(source),
        }),
        declarations,
        manifest_targets,
    })
}

/// # Errors
/// 指定された grammar で構文木を作れないとき。
fn scan_syntax_of<'source>(
    path: &Path,
    source: &'source str,
    grammar: Grammar,
) -> Result<SyntaxTree<'source>, SkippedFile> {
    SyntaxTree::from_source(source, grammar).map_err(|cause| SkippedFile::SourceUnparsable {
        path: path.to_path_buf(),
        cause,
    })
}

/// 走査で集めた、チャンク以外の材料。
///
/// [`scan_of_chunks`] の引数をまとめるためだけの型なので公開しない。
struct ScanInputs {
    file_count: usize,
    skipped_files: Vec<SkippedFile>,
    unchunkable: Vec<Location>,
    ambiguous_chunk_starts: BTreeMap<PathBuf, BTreeSet<LineNumber>>,
    excluded_test_function_count: usize,
    undersized_chunk_count: usize,
    changed_chunk_count: Option<usize>,
}

/// 集めたチャンクを総当たりで比べ、候補ペアだけを判定する。
///
/// チャンク 1 つ分（自分より後ろの全チャンクとの比較）を単位に並列で回す。
/// **先頭のチャンクほど比べる相手が多い**ので、区間を等分せず rayon の作業盗みに任せる。
///
/// 結果はチャンクの並び順で返るので、候補ペアの並びは逐次で回したときと変わらない。
///
/// Stage 2 は候補ペアが出そろってから 1 度だけ尋ねる（[`scan_semantics_of`]）。
/// **並列に回すのは Stage 1 まで**で、サーバとの会話は 1 本のセッションを順に使う。
fn scan_of_chunks(
    chunks: &[ScannedChunk],
    thresholds: ConfiguredThresholds,
    declarations: &DomainDeclarations,
    servers: LanguageServers<'_>,
    sources: &SourceTree,
    inputs: ScanInputs,
) -> Scan {
    let compared: Vec<ComparedPairs> = chunks
        .par_iter()
        .enumerate()
        .map(|(index, scanned)| {
            ComparedPairs::from_chunk(index, scanned, &chunks[index + 1..], thresholds)
        })
        .collect();

    let compared_pair_count = compared
        .iter()
        .map(|compared| compared.compared_pair_count)
        .sum();
    let pruned_pair_count = compared
        .iter()
        .map(|compared| compared.pruned_pair_count)
        .sum();
    let candidates: Vec<StructuralCandidate> = compared
        .into_iter()
        .flat_map(|compared| compared.candidates)
        .collect();

    let asked = asked_chunk_indices_of(&candidates);
    let semantics = ServedSemantics::ask(chunks, &asked, declarations, servers, sources);
    let candidate_pairs = candidates
        .into_iter()
        .map(|candidate| {
            // 言語をまたぐペアは候補にならないので、片側の grammar で引けば両側を覆う
            let grammar = chunks[candidate.chunk_a].chunk.grammar();
            candidate_pair_of(
                chunks,
                semantics.for_grammar(grammar),
                candidate,
                thresholds,
            )
        })
        .collect();
    let semantics_errors = semantics.into_errors();

    Scan {
        candidate_pairs,
        file_count: inputs.file_count,
        chunk_count: chunks.len(),
        excluded_test_function_count: inputs.excluded_test_function_count,
        undersized_chunk_count: inputs.undersized_chunk_count,
        changed_chunk_count: inputs.changed_chunk_count,
        compared_pair_count,
        pruned_pair_count,
        skipped_files: inputs.skipped_files,
        unchunkable: inputs.unchunkable,
        ambiguous_chunk_starts: inputs.ambiguous_chunk_starts,
        semantics_errors,
    }
}

/// サーバごとに尋ねた意味情報と、どのサーバにも割り振られなかったチャンクの意味情報。
///
/// **サーバごとに別々の [`ScanSemantics`] で持つ。** 1 つに合流させると、
/// [`ScanSemantics::into_error`] がチャンク順で最初の 1 件しか拾わず、
/// 2 本とも落ちたときの理由が 1 件に減る。
struct ServedSemantics<'a> {
    servers: LanguageServers<'a>,
    /// `servers` と同じ並び。
    per_server: Vec<ScanSemantics>,
    unserved: ScanSemantics,
}

impl<'a> ServedSemantics<'a> {
    /// 候補チャンク `asked` を、grammar に対応する最初のサーバへ割り振って尋ねる。
    /// どのサーバにも割り振られないチャンクは [`SemanticsUnavailable::NotAsked`] にする。
    ///
    /// **割り振るのは最初の 1 本だけ。** 同じ grammar に対応するサーバが 2 つ並んでいても、
    /// 2 つ目にはチャンクが来ないので起こさない（[`scan_semantics_of`]）。
    fn ask(
        chunks: &[ScannedChunk],
        asked: &BTreeSet<usize>,
        declarations: &DomainDeclarations,
        servers: LanguageServers<'a>,
        sources: &SourceTree,
    ) -> Self {
        let position_of = |index: &usize| servers.position_for(chunks[*index].chunk.grammar());
        let per_server = servers
            .0
            .iter()
            .enumerate()
            .map(|(position, server)| {
                let served: BTreeSet<usize> = asked
                    .iter()
                    .copied()
                    .filter(|index| position_of(index) == Some(position))
                    .collect();
                scan_semantics_of(chunks, &served, declarations, server, sources)
            })
            .collect();
        let mut unserved = ScanSemantics::not_asked(chunks.len());
        for index in asked.iter().filter(|index| position_of(index).is_none()) {
            unserved.per_chunk[*index] = ChunkSemantics::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            };
        }
        Self {
            servers,
            per_server,
            unserved,
        }
    }

    /// `grammar` のチャンクへ尋ねた意味情報。
    fn for_grammar(&self, grammar: Grammar) -> &ScanSemantics {
        match self.servers.position_for(grammar) {
            Some(position) => &self.per_server[position],
            None => &self.unserved,
        }
    }

    /// サーバの並びの順に、尋ねられなかった理由。
    fn into_errors(self) -> Vec<SemanticsError> {
        self.per_server
            .into_iter()
            .filter_map(ScanSemantics::into_error)
            .collect()
    }
}

/// 構造類似度だけで拾ったペアと、そこまでに測ったシグナル。
///
/// Stage 2 を重ねて [`CandidatePair`] になる。位置ではなく**チャンクの添字**で持つのは、
/// Stage 2 が同じチャンクへ 2 度尋ねないために、ペアをまたいで同じチャンクだと
/// 分かる必要があるため。
struct StructuralCandidate {
    chunk_a: usize,
    chunk_b: usize,
    signals: Signals,
}

/// 1 つのチャンクを、それより後ろのチャンクすべてと比べた結果。
///
/// 候補ペアと比べた数を一緒に持つ。**比べた数は候補ペアの一覧から数え直せない**
/// （閾値に届かなかった組も、入れ子で比べなかった組も一覧には出ない）。
struct ComparedPairs {
    candidates: Vec<StructuralCandidate>,
    compared_pair_count: usize,
    pruned_pair_count: usize,
}

impl ComparedPairs {
    /// `scanned` を `following`（並びの中でそれより後ろにあるチャンク）すべてと比べる。
    ///
    /// `index` は `scanned` がチャンクの並びの何番目か。`following` はその次から始まるので、
    /// 相手の添字は `index + 1 + <その中での位置>`。
    ///
    /// 候補かどうかは [`is_structurally_similar`] に聞く。**同じ条件をここに書き直すと、
    /// 判定が「似ている」と見なす範囲と候補に拾う範囲が黙ってずれる**
    /// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。
    fn from_chunk(
        index: usize,
        scanned: &ScannedChunk,
        following: &[ScannedChunk],
        thresholds: ConfiguredThresholds,
    ) -> Self {
        let chunk = &scanned.chunk;
        let mut candidates = Vec::new();
        let mut compared_pair_count = 0;
        let mut pruned_pair_count = 0;

        for (offset, other) in following.iter().enumerate() {
            let other_chunk = &other.chunk;

            let neither_targeted = !scanned.targeted && !other.targeted;
            if neither_targeted
                || !chunk.grammar().same_language_as(other_chunk.grammar())
                || is_nested(chunk, other_chunk)
            {
                continue;
            }
            compared_pair_count += 1;

            if is_ruled_out_by_ceiling(chunk, other_chunk, thresholds.structural_similarity()) {
                pruned_pair_count += 1;
                continue;
            }

            let signals = declared_signals_of(
                (chunk, scanned.declared.as_ref()),
                (other_chunk, other.declared.as_ref()),
                [chunk.path(), other_chunk.path()],
            );
            if !is_structurally_similar(
                signals.structural_similarity(),
                thresholds.structural_similarity(),
            ) {
                continue;
            }

            candidates.push(StructuralCandidate {
                chunk_a: index,
                chunk_b: index + 1 + offset,
                signals,
            });
        }

        Self {
            candidates,
            compared_pair_count,
            pruned_pair_count,
        }
    }
}

/// 候補ペアに Stage 2 を重ねて判定する。
fn candidate_pair_of(
    chunks: &[ScannedChunk],
    semantics: &ScanSemantics,
    candidate: StructuralCandidate,
    thresholds: ConfiguredThresholds,
) -> CandidatePair {
    let signals = signals_with_semantics_of(
        candidate.signals,
        &semantics.per_chunk[candidate.chunk_a],
        &semantics.per_chunk[candidate.chunk_b],
    );

    CandidatePair {
        location_a: start_of(&chunks[candidate.chunk_a].chunk),
        location_b: start_of(&chunks[candidate.chunk_b].chunk),
        classification: classification_of(&signals, thresholds),
    }
}

/// Stage 1 のシグナルに、両側のチャンクへ尋ねた Stage 2 を重ねる。
///
/// **片方でも尋ねられていなければ、その理由を両方のシグナルに出す。** 比べる相手が
/// 無いので測れておらず、取れなかった理由をそのまま出す
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
fn signals_with_semantics_of(
    signals: Signals,
    semantics_a: &ChunkSemantics,
    semantics_b: &ChunkSemantics,
) -> Signals {
    match (semantics_a, semantics_b) {
        (ChunkSemantics::Asked(asked_a), ChunkSemantics::Asked(asked_b)) => signals
            .with_semantics(
                asked_type_signature_match_of(&asked_a.type_signature, &asked_b.type_signature),
                asked_caller_domain_overlap_of(&asked_a.caller_domains, &asked_b.caller_domains),
            )
            .with_callee_domain_overlap(asked_callee_domain_overlap_of(
                &asked_a.callee_domains,
                &asked_b.callee_domains,
            )),
        (ChunkSemantics::Unavailable { reason }, _)
        | (_, ChunkSemantics::Unavailable { reason }) => signals
            .with_semantics(
                TypeSignatureMatch::Unavailable { reason: *reason },
                CallerDomainOverlap::Unavailable { reason: *reason },
            )
            .with_callee_domain_overlap(CalleeDomainOverlap::Unavailable { reason: *reason }),
        (ChunkSemantics::NoName, _) | (_, ChunkSemantics::NoName) => signals
            .with_semantics(TypeSignatureMatch::NoName, CallerDomainOverlap::NoName)
            .with_callee_domain_overlap(CalleeDomainOverlap::NoName),
        (ChunkSemantics::NotACandidate, _) | (_, ChunkSemantics::NotACandidate) => signals
            .with_semantics(
                TypeSignatureMatch::Unavailable {
                    reason: SemanticsUnavailable::NotACandidate,
                },
                CallerDomainOverlap::Unavailable {
                    reason: SemanticsUnavailable::NotACandidate,
                },
            )
            .with_callee_domain_overlap(CalleeDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotACandidate,
            }),
    }
}

/// 候補ペアに現れるチャンクの添字。**同じチャンクは 1 つにまとまる。**
///
/// 1 つのチャンクは複数の候補ペアに現れるので、ペアごとに尋ねると同じ問い合わせを
/// 何度も送ることになる（`docs/dryguard-plan.md`「候補ペアに対してだけ問い合わせる」）。
fn asked_chunk_indices_of(candidates: &[StructuralCandidate]) -> BTreeSet<usize> {
    candidates
        .iter()
        .flat_map(|candidate| [candidate.chunk_a, candidate.chunk_b])
        .collect()
}

/// 走査した全チャンクについて、Stage 2 に尋ねた結果。
///
/// チャンクと同じ並びで**全数**を持つ。ペアを組むときに添字で引き当てられるので、
/// 「尋ねたはずのチャンクが見つからない」という状態を作らずに済む
/// (`rules/coding.md`「不正な状態を型で表現できなくする」)。
struct ScanSemantics {
    per_chunk: Vec<ChunkSemantics>,
    setup_error: Option<SemanticsError>,
}

impl ScanSemantics {
    /// どのチャンクにも尋ねていない形。
    fn not_asked(chunk_count: usize) -> Self {
        Self {
            per_chunk: (0..chunk_count)
                .map(|_| ChunkSemantics::NotACandidate)
                .collect(),
            setup_error: None,
        }
    }

    /// 尋ねた結果を採らない形。`asked` のチャンクだけが取れなかった理由を持つ。
    ///
    /// **尋ねる前に止まったときと、終わらせるのに失敗したときの両方で使う。**
    /// 異常終了したサーバの答えを採らないのは [`semantics_of`] と同じ理由。
    fn from_failure(chunk_count: usize, asked: &BTreeSet<usize>, cause: SemanticsError) -> Self {
        let reason = unavailable_of(&cause);

        Self {
            per_chunk: (0..chunk_count)
                .map(|index| {
                    if asked.contains(&index) {
                        return ChunkSemantics::Unavailable { reason };
                    }
                    ChunkSemantics::NotACandidate
                })
                .collect(),
            setup_error: Some(cause),
        }
    }

    /// Stage 2 を尋ねられなかった理由。尋ねられた / そもそも尋ねなかったときは `None`。
    ///
    /// **先に落ちたものを出す**（後の失敗で上書きすると、何が起きたのかが入れ替わる）。
    /// [`asked_scan_semantics_of`] は型シグネチャをすべて送ってから参照元を、参照元を
    /// すべて送ってから呼び出し先を送るので、**チャンクを 1 つずつ見て結果を確かめる形に
    /// すると、尋ねた順と食い違う**（チャンク 0 の参照元が、チャンク 1 の型シグネチャより
    /// 先に落ちたことになってしまう）。
    ///
    /// 取り出すのに自分を消費するのは、`ClientError` を複製できないため。
    fn into_error(self) -> Option<SemanticsError> {
        if self.setup_error.is_some() {
            return self.setup_error;
        }

        let mut first_signature_error = None;
        let mut first_caller_error = None;
        let mut first_callee_error = None;
        for semantics in self.per_chunk {
            let ChunkSemantics::Asked(asked) = semantics else {
                continue;
            };
            let AskedChunkSemantics {
                type_signature,
                caller_domains,
                callee_domains,
            } = *asked;

            first_signature_error = first_signature_error.or_else(|| type_signature.err());
            first_caller_error = first_caller_error.or_else(|| caller_domains.into_error());
            first_callee_error = first_callee_error.or_else(|| callee_domains.err());
        }

        first_signature_error
            .or(first_caller_error)
            .or(first_callee_error)
            .map(SemanticsError::Client)
    }
}

/// 1 つのチャンクについて、Stage 2 に尋ねた結果。
///
/// 落ちた理由そのものは持たない形（`Unavailable`）と、往復の失敗を持つ形（`Asked`）が
/// 混ざるのは、**尋ねる前に止まる失敗は走査全体で 1 度しか起きない**ため。
/// セッションはサーバにつき 1 本なので、起動や握手に失敗すればそのサーバの候補チャンクが同時に落ちる。
enum ChunkSemantics {
    /// 候補ペアに現れないので尋ねていない。
    NotACandidate,
    /// 尋ねる前に止まった / 尋ねた結果を採らなかった。
    Unavailable {
        /// 取れなかった理由。
        reason: SemanticsUnavailable,
    },
    /// 名前を持たず、尋ねる位置を決められなかった。
    NoName,
    /// 尋ねた。
    ///
    /// **箱に入れる。** 走査は全チャンクぶんを並べて持つので、尋ねなかったチャンクまで
    /// 3 つの問い合わせの結果の大きさを取ることになる。
    Asked(Box<AskedChunkSemantics>),
}

/// 1 つのチャンクへ尋ねた結果。
struct AskedChunkSemantics {
    /// 型シグネチャを尋ねた結果。
    type_signature: Result<TypeSignatureOutcome, ClientError>,
    /// 参照元を尋ねた結果。**印が無ければ尋ねていない**。
    caller_domains: AskedCallerDomains,
    /// 呼び出し先を尋ねた結果。**印の有無によらず尋ねる**（[`asked_semantics_of`]）。
    callee_domains: Result<CalleeDomainsOutcome, ClientError>,
}

/// 候補ペアに現れるチャンクへ、Stage 2 のシグナルを尋ねる。
///
/// **サーバは 1 つにつき 1 度だけ起こす。** 候補ペアごとに起こすと、起動と握手と
/// プロジェクトの読み込みが候補ペアの数だけ走る（`tests/corpus/src` で 65 回）。
///
/// 根は**候補ペアに現れるファイル**から決め、そこから上へプロジェクトの印を探す
/// （[`WorkspaceRoot::enclosing_project`]）。走査の根をそのまま渡さないのは、
/// 開かせないファイルまで含む位置をサーバに見せないため
/// （`docs/dryguard-plan.md`「Stage 2: 意味情報収集」）。
///
/// **候補ペアが 1 組も無ければサーバを起こさない**。似ていないペアの判定は Stage 2 で
/// 変わらないので、起動と読み込みの待ち時間だけが増える。
fn scan_semantics_of(
    chunks: &[ScannedChunk],
    asked: &BTreeSet<usize>,
    declarations: &DomainDeclarations,
    server: &ServerCommand,
    sources: &SourceTree,
) -> ScanSemantics {
    if asked.is_empty() {
        return ScanSemantics::not_asked(chunks.len());
    }

    let documents = match documents_of(chunks, asked) {
        Ok(documents) => documents,
        Err(cause) => return ScanSemantics::from_failure(chunks.len(), asked, cause),
    };
    let paths = asked_paths_of(chunks, asked);
    let root = match WorkspaceRoot::enclosing_project(&paths, server.project_markers()) {
        Ok(root) => root,
        Err(cause) => {
            return ScanSemantics::from_failure(
                chunks.len(),
                asked,
                SemanticsError::Workspace(cause),
            );
        }
    };

    let client = match Client::start(server) {
        Ok(client) => client,
        Err(cause) => {
            return ScanSemantics::from_failure(chunks.len(), asked, SemanticsError::Client(cause));
        }
    };
    let mut session = match client.handshake(root.workspace_root()) {
        Ok(session) => session,
        Err(cause) => {
            return ScanSemantics::from_failure(chunks.len(), asked, SemanticsError::Client(cause));
        }
    };

    let semantics = asked_scan_semantics_of(
        &mut session,
        &root,
        chunks,
        (asked, &documents),
        declarations,
        sources,
        staged_documents_of(sources, server),
    );

    // **答えを受け取っていても、異常終了したサーバの答えは採らない**（[`semantics_of`]）。
    if let Err(cause) = session.shutdown() {
        return ScanSemantics::from_failure(chunks.len(), asked, SemanticsError::Client(cause));
    }

    semantics
}

/// 候補ペアに現れるファイルを、サーバに開かせる形にしたもの。
///
/// **ファイル 1 つにつき 1 本**にして、チャンクの側は添字で指す。`SourceDocument` は
/// 中身を自分の `String` に持つので、チャンクごとに作ると 1 ファイルから N 個
/// 切り出したときに同じ中身が N 本残る（[`ScannedChunk`] が `Arc` で避けているのと
/// 同じ膨らみが、開かせる側で戻ってしまう）。
struct AskedDocuments {
    documents: Vec<SourceDocument>,
    /// `asked` と同じ並び。そのチャンクの中身を持つ [`AskedDocuments::documents`] の添字。
    document_of_chunk: Vec<usize>,
}

/// 候補ペアに現れるチャンクのファイルを、サーバに開かせる形にする。
///
/// 同じファイルから切り出したチャンクは、同じドキュメントを指す。
///
/// # Errors
///
/// どれか 1 つでも開かせる形にできないとき。
fn documents_of(
    chunks: &[ScannedChunk],
    asked: &BTreeSet<usize>,
) -> Result<AskedDocuments, SemanticsError> {
    let mut documents = Vec::new();
    let mut document_of_chunk = Vec::with_capacity(asked.len());
    let mut document_of_path: BTreeMap<&Path, usize> = BTreeMap::new();

    for &index in asked {
        let scanned = &chunks[index];
        let path = scanned.chunk.path();

        let document_index = match document_of_path.get(path) {
            Some(&document_index) => document_index,
            None => {
                let document_index = documents.len();

                documents.push(document_of(&scanned.chunk, &scanned.source)?);
                document_of_path.insert(path, document_index);
                document_index
            }
        };
        document_of_chunk.push(document_index);
    }

    Ok(AskedDocuments {
        documents,
        document_of_chunk,
    })
}

/// 候補ペアに現れるチャンクが属するファイル。ワークスペースの根を決める材料。
fn asked_paths_of(chunks: &[ScannedChunk], asked: &BTreeSet<usize>) -> Vec<PathBuf> {
    // **ファイルは 1 度だけ挙げる。** 1 つのファイルから N 個のチャンクを切り出すと、
    // 同じパスについて祖先を辿る `is_file` が N 回走る（印がどこにも無い木では、
    // 1 回あたりファイルシステムの根まで辿る）。
    let unique: BTreeSet<PathBuf> = asked
        .iter()
        .map(|&index| chunks[index].chunk.path().to_path_buf())
        .collect();

    unique.into_iter().collect()
}

/// 作業ツリーと異なる担当言語のファイル。根と問い合わせ対象は広げない。
#[derive(Default)]
struct StagedDocuments {
    absent: Vec<SourceDocument>,
    modified: Vec<SourceDocument>,
}

impl StagedDocuments {
    fn open_in(&self, session: &mut Session) -> Result<(), ClientError> {
        for document in &self.absent {
            session.open_document(document)?;
        }
        // tsserver は import 先がまだ無かったときの解決失敗を覚えている。
        // 欠落同士の依存も扱えるよう、最後のファイルが揃う前に開いた TS / TSX だけを
        // 他を開いたまま開き直す。依存グラフや tsconfig の解決規則をここに複製しない。
        for document in self.absent.iter().rev().skip(1) {
            if matches!(
                Grammar::of_path(document.path()),
                Some(Grammar::TypeScript | Grammar::Tsx)
            ) {
                session.close_document(document)?;
                session.open_document(document)?;
            }
        }
        for document in &self.modified {
            session.open_document(document)?;
        }
        Ok(())
    }
}

fn staged_documents_of(sources: &SourceTree, server: &ServerCommand) -> StagedDocuments {
    let mut staged = StagedDocuments::default();
    let SourceTree::Index { index, .. } = sources else {
        return staged;
    };
    let supported =
        |path: &Path| Grammar::of_path(path).is_some_and(|grammar| server.supports(grammar));
    for (path, text, difference) in index.differing_sources(supported) {
        // URI にできない候補外のパスがあっても、無関係なペアの問い合わせを止めない。
        // 候補自身の変換エラーは documents_of で先に報告する。
        let Ok(document) = SourceDocument::new(path, text.to_owned()) else {
            continue;
        };
        match difference {
            WorkTreeDifference::Absent => staged.absent.push(document),
            WorkTreeDifference::Modified => staged.modified.push(document),
        }
    }
    staged
}

/// 開かせたドキュメントに、チャンクごとの hover と references と callHierarchy を尋ねる。
///
/// **hover をすべて先に送る。** references は先の作業の落ち着きを待つので
/// （`tests/semantics.rs` の `test_caller_domains_asked_after_a_type_signature_are_still_complete`）、
/// 1 チャンクずつ交互に送ると読み込み中に計算された答えを受け取る。callHierarchy は
/// [`asked_semantics_of`] と同じく最後に送る。
///
/// **呼び出し先はチャンクごとに尋ねる。** 答えは関数ごとに違うので、所属のように
/// ファイル単位へは畳めない（`rules/architecture.md`
/// 「ファイル単位で決まる答えをチャンク単位で問い合わせない」の対象外の側）。
///
/// **hover の側の落ち着きは、この順序が担っているのではない。** hover 自身が
/// 落ち着くまで尋ね直す（`lsp::Connection::hover`）ので、並べ替えても綴りは変わらない。
///
/// **1 つが落ちても残りを尋ねる。** 途中で降りると、取れていたシグナルまで
/// 「測れない」に化ける（[`AskedSemantics`]）。
fn asked_scan_semantics_of(
    session: &mut Session,
    root: &ProjectRoot,
    chunks: &[ScannedChunk],
    (asked, documents): (&BTreeSet<usize>, &AskedDocuments),
    declarations: &DomainDeclarations,
    sources: &SourceTree,
    staged: StagedDocuments,
) -> ScanSemantics {
    if let Err(cause) = staged.open_in(session) {
        return ScanSemantics::from_failure(chunks.len(), asked, SemanticsError::Client(cause));
    }
    // index 版を先に開いた候補には Session が didOpen を重ねて送らない。
    for document in &documents.documents {
        if let Err(cause) = session.open_document(document) {
            return ScanSemantics::from_failure(chunks.len(), asked, SemanticsError::Client(cause));
        }
    }

    let askable = askable_chunks_of(chunks, asked, documents);
    let mut declarations_cache = RustDeclarationCache::new(sources.clone());
    let mut swift_declarations_cache = SwiftDeclarationCache::new(sources.clone());
    let signatures: Vec<Result<TypeSignatureOutcome, ClientError>> = askable
        .iter()
        .map(|askable| {
            resolved_type_signature_outcome_of(
                session,
                &chunks[askable.index].chunk,
                askable.document,
                askable.position,
                &mut declarations_cache,
                &mut swift_declarations_cache,
                sources,
            )
        })
        .collect();
    // **所属はファイルごとに 1 度だけ、尋ねる相手が現れたときに確かめる。**
    // チャンクごとに尋ねると同じ答えのための往復が N 回走り、先にまとめて尋ねると
    // **名前を持つチャンクが 1 つも無いファイル**（無名のコールバックだけのファイルなど）
    // にも往復が 1 回走る。そちらの答えは `NoName` にしかならない。
    let mut memberships: Vec<Option<AskedMembership>> =
        documents.documents.iter().map(|_| None).collect();
    let mut reference_sources = ReferenceSources::new(sources.clone());
    let mut callers = Vec::with_capacity(askable.len());
    for askable in &askable {
        let membership = memberships[askable.document_index]
            .get_or_insert_with(|| AskedMembership::ask(session, root, askable.document));

        callers.push(AskedCallerDomains::ask(
            session,
            membership,
            askable.document,
            askable.position,
            declarations,
            &mut reference_sources,
        ));
    }
    let callees: Vec<Result<CalleeDomainsOutcome, ClientError>> = askable
        .iter()
        .map(|askable| {
            callee_domains_outcome_of(session, askable.document, askable.position, declarations)
        })
        .collect();

    ScanSemantics {
        per_chunk: per_chunk_semantics_of(
            chunks.len(),
            asked,
            &askable,
            AskedOutcomes {
                signatures,
                callers,
                callees,
            },
        ),
        setup_error: None,
    }
}

/// 尋ねる位置が決まったチャンクへ尋ねた結果。どれも [`AskableChunk`] と同じ並び。
///
/// [`per_chunk_semantics_of`] の引数をまとめるためだけの型なので公開しない。
struct AskedOutcomes {
    signatures: Vec<Result<TypeSignatureOutcome, ClientError>>,
    callers: Vec<AskedCallerDomains>,
    callees: Vec<Result<CalleeDomainsOutcome, ClientError>>,
}

/// 尋ねる位置が決まったチャンク。
///
/// 名前を持たないチャンクはここに入らない。**サーバの失敗ではない**ので、
/// 尋ねずに [`ChunkSemantics::NoName`] として残す。
struct AskableChunk<'a> {
    index: usize,
    document: &'a SourceDocument,
    /// そのチャンクの中身を持つ [`AskedDocuments::documents`] の添字。
    /// **ファイル単位で 1 度だけ確かめる所属**を引くのに使う。
    document_index: usize,
    position: SourcePosition,
}

/// 候補ペアに現れるチャンクのうち、尋ねる位置が決まったもの。
fn askable_chunks_of<'a>(
    chunks: &[ScannedChunk],
    asked: &BTreeSet<usize>,
    documents: &'a AskedDocuments,
) -> Vec<AskableChunk<'a>> {
    asked
        .iter()
        .zip(&documents.document_of_chunk)
        .filter_map(|(&index, &document_index)| {
            chunks[index]
                .chunk
                .name_position()
                .map(|position| AskableChunk {
                    index,
                    document: &documents.documents[document_index],
                    document_index,
                    position,
                })
        })
        .collect()
}

/// 尋ねた結果を、チャンクと同じ並びに戻す。
///
/// `outcomes` の中身は `askable` と同じ並び。
fn per_chunk_semantics_of(
    chunk_count: usize,
    asked: &BTreeSet<usize>,
    askable: &[AskableChunk<'_>],
    outcomes: AskedOutcomes,
) -> Vec<ChunkSemantics> {
    let mut per_chunk: Vec<ChunkSemantics> = (0..chunk_count)
        .map(|index| unasked_chunk_semantics_of(index, asked))
        .collect();

    let answers = outcomes
        .signatures
        .into_iter()
        .zip(outcomes.callers)
        .zip(outcomes.callees);
    for (askable, ((type_signature, caller_domains), callee_domains)) in askable.iter().zip(answers)
    {
        per_chunk[askable.index] = ChunkSemantics::Asked(Box::new(AskedChunkSemantics {
            type_signature,
            caller_domains,
            callee_domains,
        }));
    }

    per_chunk
}

/// 尋ねなかったチャンクの結果。
///
/// 候補ペアに現れなければ「尋ねていない」。現れるのにここに残るのは、
/// **名前が無くて尋ねる位置を決められなかった**チャンクだけ
/// （尋ねたチャンクは [`per_chunk_semantics_of`] が置き換える）。
fn unasked_chunk_semantics_of(index: usize, asked: &BTreeSet<usize>) -> ChunkSemantics {
    if asked.contains(&index) {
        return ChunkSemantics::NoName;
    }
    ChunkSemantics::NotACandidate
}

/// 突き合わせるまでもなく、構造類似度が閾値に届かないと分かるペアか。
///
/// トークン列の長さから出る上限を [`is_structurally_similar`] に渡して聞く。
/// **同じ条件をここに書き直さない**のは [`ComparedPairs::from_chunk`] と同じ理由で、
/// 判定が「似ている」と見なす範囲と飛ばす範囲が黙ってずれるため。
///
/// **これは判定の先取りではない。** 上限は実際の類似度を下回らないので
/// (`TokenSequence::similarity_ceiling_with`)、飛ばしたペアが候補になることはない。
/// 飛ばす / 飛ばさないで候補ペアが変わらないことが、この関数を置ける条件そのもの。
///
/// どちらかにトークンが無いときは飛ばさない。**それは長さで確定したのではなく
/// 測れないケース**で、`NoTokens` として `signals_of` が構造に出す。
fn is_ruled_out_by_ceiling(chunk_a: &Chunk, chunk_b: &Chunk, threshold: Threshold) -> bool {
    let (Some(tokens_a), Some(tokens_b)) = (chunk_a.tokens(), chunk_b.tokens()) else {
        return false;
    };

    let ceiling = StructuralSimilarity::Measured(tokens_a.similarity_ceiling_with(tokens_b));

    !is_structurally_similar(ceiling, threshold)
}

/// 同じファイルにあって範囲が重なる 2 つのチャンクか（外側の関数とその中の関数）。
///
/// 入れ子の組は同じコードを二重に数えているだけなので比べない。**別のファイルに
/// 同じ形があれば見つけたい**ので、内側のチャンク自体は落とさない。
fn is_nested(chunk_a: &Chunk, chunk_b: &Chunk) -> bool {
    let same_file = chunk_a.path() == chunk_b.path();

    same_file && chunk_a.lines().overlaps(chunk_b.lines())
}

/// そのチャンクの始まりを指す位置。`compare` にそのまま渡せる形。
fn start_of(chunk: &Chunk) -> Location {
    Location::new(chunk.path().to_path_buf(), chunk.lines().start())
}

/// コードベース全体を走査した結果。
///
/// 候補ペアだけでなく、走査した量と飛ばしたものも持つ。**出た候補の数だけでは
/// 「見ていないもの」が分からない**（`rules/architecture.md`
/// 「取れなかったシグナルを既定値で埋めない」）。
#[derive(Debug)]
pub struct Scan {
    candidate_pairs: Vec<CandidatePair>,
    file_count: usize,
    chunk_count: usize,
    excluded_test_function_count: usize,
    undersized_chunk_count: usize,
    changed_chunk_count: Option<usize>,
    compared_pair_count: usize,
    pruned_pair_count: usize,
    skipped_files: Vec<SkippedFile>,
    unchunkable: Vec<Location>,
    ambiguous_chunk_starts: BTreeMap<PathBuf, BTreeSet<LineNumber>>,
    semantics_errors: Vec<SemanticsError>,
}

impl Scan {
    /// 構造類似度が閾値に届いたペアと、その判定。列挙した順に並ぶ。
    pub fn candidate_pairs(&self) -> &[CandidatePair] {
        &self.candidate_pairs
    }

    /// `check` が差分で絞る前に、同じ `file:line` に複数の開始位置を見つけたか。
    /// `scan` は除外を使わないため調べない。
    pub fn has_ambiguous_start(&self, location: &Location) -> bool {
        self.ambiguous_chunk_starts
            .get(location.path())
            .is_some_and(|starts| starts.contains(&location.line()))
    }

    /// Stage 2 を尋ねられなかった理由。尋ねられた / そもそも尋ねなかったときは `None`。
    ///
    /// **どのシグナルが取れなかったかはここに出ない。** それは候補ペアごとの判定の根拠が
    /// 1 つずつ持つ。ここが持つのは、シグナルの側が [`SemanticsUnavailable`] としか
    /// 言えない分——**利用者が環境を直すのに要る、サーバが見つからないのか
    /// 握手に失敗したのか**——だけ（[`MeasuredPair::semantics_error`] と同じ）。
    ///
    /// 複数の言語を走査した場合は最初のエラーを返す。
    pub fn semantics_error(&self) -> Option<&SemanticsError> {
        self.semantics_errors.first()
    }

    /// 言語ごとのサーバで起きたエラー。TypeScript、Rust の順。
    pub fn semantics_errors(&self) -> &[SemanticsError] {
        &self.semantics_errors
    }

    /// 走査の対象になった、指定言語のソースファイルの数。
    pub fn file_count(&self) -> usize {
        self.file_count
    }

    /// 比べたチャンクの数。[`Scan::undersized_chunk_count`] の分は含まない。
    pub fn chunk_count(&self) -> usize {
        self.chunk_count
    }

    /// チャンクにしなかった `test function` の数（[`TestFunctions::Excluded`]）。
    ///
    /// **黙って落とさない**のは [`Scan::pruned_pair_count`] と同じ理由で、外した数が
    /// 読めないと「比べて似ていなかった」と「そもそも比べていない」を区別できない。
    pub fn excluded_test_function_count(&self) -> usize {
        self.excluded_test_function_count
    }

    /// 比べるには小さすぎるとして候補列挙に入れなかったチャンクの数（[`Chunk::is_undersized`]）。
    ///
    /// 黙って落とさない理由は [`Scan::excluded_test_function_count`] と同じ。
    ///
    /// 長さの上限で突き合わせを省くのとは違い、**これは候補ペアを変える**。それでも判定の
    /// 先取りではなく比べる相手の線引きで、どれとも構造類似度 1.0 で並ぶ短さを、
    /// 判定に渡す前に母集団から外している（`compare` は名指しされれば比べる）。
    pub fn undersized_chunk_count(&self) -> usize {
        self.undersized_chunk_count
    }

    /// 変わった行を含むチャンクの数。`check --diff` のときだけ `Some`。
    ///
    /// [`Scan::chunk_count`] の内訳で、小さすぎるチャンクと外したテスト関数は含まない。
    /// **0 件を候補ペアの 0 件と区別できるように出す** — 変更が無かったのか、変えたが
    /// 似たコードが無かったのかは、候補の数だけでは読めない。
    pub fn changed_chunk_count(&self) -> Option<usize> {
        self.changed_chunk_count
    }

    /// 実際に比べたペアの数。入れ子の組は含まない。
    ///
    /// `check --diff` では、少なくとも片方が変更を含む組だけを数える。
    ///
    /// **長さの上限だけで確定したペアもここに数える**（[`Scan::pruned_pair_count`]）。
    /// 飛ばしたのではなく安く比べただけなので、比べた数からは外さない。
    pub fn compared_pair_count(&self) -> usize {
        self.compared_pair_count
    }

    /// 比べたペアのうち、トークン列の長さから出る上限だけで確定した数。
    ///
    /// [`Scan::compared_pair_count`] の内訳で、残りが gram を突き合わせたペア。
    /// **黙って飛ばさない**のは、どれだけ省いたかが読めないと
    /// 「比べた」の意味が回ごとに変わって見えるため。
    pub fn pruned_pair_count(&self) -> usize {
        self.pruned_pair_count
    }

    /// 読めなかった・構文木にできなかったファイル。
    pub fn skipped_files(&self) -> &[SkippedFile] {
        &self.skipped_files
    }

    /// 構文エラーで切り出せなかった関数の位置。
    pub fn unchunkable(&self) -> &[Location] {
        &self.unchunkable
    }
}

/// 構造類似度が閾値に届いたペアと、その判定。
#[derive(Debug)]
pub struct CandidatePair {
    location_a: Location,
    location_b: Location,
    classification: Classification,
}

impl CandidatePair {
    /// 先に列挙したほうのチャンクの位置。
    pub fn location_a(&self) -> &Location {
        &self.location_a
    }

    /// 後に列挙したほうのチャンクの位置。
    pub fn location_b(&self) -> &Location {
        &self.location_b
    }

    /// このペアの判定と根拠。
    pub fn classification(&self) -> &Classification {
        &self.classification
    }
}

/// 走査の途中で飛ばしたファイルと、その理由。
///
/// どのファイルを飛ばしたかを残すのは、黙って落とすと**対象に入っていたのか
/// 除外されたのか**を読む側が区別できないため。
#[derive(Debug)]
pub enum SkippedFile {
    /// 拡張子から grammar を選べなかった。
    UnreadableExtension { path: PathBuf },
    /// ファイルを読めなかった。
    SourceUnreadable { path: PathBuf, cause: io::Error },
    /// ファイルは読めたが、構文木にできなかった。
    SourceUnparsable { path: PathBuf, cause: ParseError },
}

impl fmt::Display for SkippedFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnreadableExtension { path } => {
                write!(formatter, "{}: 読める拡張子ではありません", path.display())
            }
            Self::SourceUnreadable { path, cause } => {
                write!(formatter, "{}: 読めません: {cause}", path.display())
            }
            Self::SourceUnparsable { path, cause } => {
                write!(formatter, "{}: 読み解けません: {cause}", path.display())
            }
        }
    }
}

impl Error for SkippedFile {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::UnreadableExtension { .. } => None,
            Self::SourceUnreadable { cause, .. } => Some(cause),
            Self::SourceUnparsable { cause, .. } => Some(cause),
        }
    }
}

/// 走査を始められなかった理由。
///
/// **直す先ごとに分ける**（`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」）。
/// 根のディレクトリの話と、`dryguard.toml` の宣言の話。
#[derive(Debug)]
pub enum ScanError {
    /// 走査対象のファイルを集められなかった。
    Codebase(CodebaseError),
    /// 走査対象のファイルが、名前の違う 2 つの宣言に当たった。
    AmbiguousDomain(AmbiguousDomain),
}

impl fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codebase(cause) => write!(formatter, "{cause}"),
            Self::AmbiguousDomain(cause) => write!(formatter, "{cause}"),
        }
    }
}

impl Error for ScanError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Codebase(cause) => Some(cause),
            Self::AmbiguousDomain(cause) => Some(cause),
        }
    }
}

/// `check --diff` を始められなかった理由。
///
/// [`ScanError`] にバリアントを足さないのは、`scan` が返さない git の失敗を
/// `scan` の呼び出し側に分岐させないため。
#[derive(Debug)]
pub enum CheckError {
    /// 変わった行、または index の版を集められなかった。
    Diff(DiffError),
    /// 走査を始められなかった。
    Scan(ScanError),
}

impl fmt::Display for CheckError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Diff(cause) => write!(formatter, "{cause}"),
            Self::Scan(cause) => write!(formatter, "{cause}"),
        }
    }
}

impl Error for CheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Diff(cause) => Some(cause),
            Self::Scan(cause) => Some(cause),
        }
    }
}

/// チャンクを取り出せなかった理由。
///
/// どちらの位置で失敗したかを持つ。`compare` は 2 箇所を受け取るので、
/// 位置が分からないと利用者はどちらを直せばよいか分からない。
#[derive(Debug)]
pub enum ChunkPairError {
    /// 異なる言語の構文は同じ正規化トークン列で比較できない。
    DifferentLanguages {
        location_a: Location,
        location_b: Location,
    },
    /// 拡張子から grammar を選べなかった。
    ///
    /// 読める拡張子でないファイルは、読めたふりをせずここで断る。TypeScript の
    /// grammar で当てても**読めた範囲だけが構造として出る**ので、判定が
    /// 「似ていない」なのか「読めていない」なのか区別できなくなる。
    UnreadableExtension { location: Location },
    /// ファイルを読めなかった。
    SourceUnreadable {
        location: Location,
        cause: io::Error,
    },
    /// ファイルは読めたが、構文木にできなかった。
    SourceUnparsable {
        location: Location,
        cause: ParseError,
    },
    /// 構文木にはできたが、チャンクを切り出せなかった。
    ChunkingFailed {
        location: Location,
        cause: ChunkingError,
    },
}

impl fmt::Display for ChunkPairError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DifferentLanguages {
                location_a,
                location_b,
            } => {
                write!(
                    formatter,
                    "異なる言語の関数は比較できません: {location_a} / {location_b}"
                )
            }
            Self::UnreadableExtension { location } => {
                let readable = Grammar::readable_extensions()
                    .map(|extension| format!(".{extension}"))
                    .collect::<Vec<_>>()
                    .join(" / ");
                write!(
                    formatter,
                    "{location} の言語を拡張子から判定できません（対応: {readable}）。--lang を指定しても未対応の拡張子は読み取れません"
                )
            }
            Self::SourceUnreadable { location, cause } => {
                write!(formatter, "{location} のファイルを読めません: {cause}")
            }
            Self::SourceUnparsable { location, cause } => {
                write!(formatter, "{location} のファイルを読み解けません: {cause}")
            }
            Self::ChunkingFailed { location, cause } => {
                write!(formatter, "{location} から切り出せません: {cause}")
            }
        }
    }
}

impl Error for ChunkPairError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::DifferentLanguages { .. } => None,
            Self::UnreadableExtension { .. } => None,
            Self::SourceUnreadable { cause, .. } => Some(cause),
            Self::SourceUnparsable { cause, .. } => Some(cause),
            Self::ChunkingFailed { cause, .. } => Some(cause),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::classification::reason::Reason;
    use crate::classification::signal::ModuleSeparation;
    use crate::classification::verdict::Verdict;
    use crate::line_number::LineNumber;
    use crate::semantics::resolved_type::TracedTypeNames;
    use crate::semantics::type_signature::normalized_outcome_of;
    use crate::similarity::Similarity;
    use crate::syntax::chunk::AnnotatedPositions;
    use crate::test_support::{
        declarations_at, line, missing_server, overload_count, signature_text,
    };

    fn measured(value: f64) -> Similarity {
        Similarity::new(value).expect("テストが渡す値は 0.0-1.0")
    }

    #[test]
    fn test_server_for_picks_the_first_server_that_supports_the_grammar() {
        let servers = [missing_server(), ServerCommand::typescript()];

        let server = LanguageServers::new(&servers).server_for(Grammar::Tsx);

        assert_eq!(
            server.map(ServerCommand::program),
            Some(missing_server().program())
        );
    }

    #[test]
    fn test_server_for_finds_none_when_no_server_supports_the_grammar() {
        let servers = [ServerCommand::typescript()];

        let server = LanguageServers::new(&servers).server_for(Grammar::Rust);

        assert_eq!(server, None);
    }

    #[test]
    fn test_caller_domain_overlap_keeps_reference_source_failures_on_either_side() {
        let cause = crate::semantics::caller_domain::ReferenceSourceError::Unreadable {
            path: PathBuf::from("/repo/caller.rs"),
        };
        let failed = CallerDomainsOutcome::UnclassifiedReference(cause.clone());
        for (left, right) in [
            (&failed, &CallerDomainsOutcome::NoReferences),
            (&CallerDomainsOutcome::NoReferences, &failed),
        ] {
            assert_eq!(
                caller_domain_overlap_of(left, right),
                CallerDomainOverlap::UnclassifiedReference(cause.clone())
            );
        }
    }

    /// 尋ねる前に止まった理由が、シグナルの側でも別々のままかを見る。
    ///
    /// **例外的に内部の関数を直接呼ぶ。** 根を決められない / 開かせる形にできないは
    /// Windows のパスでしか起きない（別ドライブに共通の祖先が無い・UNC を URI に
    /// できない。Issue #112）ので、**この対応付けを外から通せる入力が Linux に無い**。
    /// 対応付けを固定しないまま置くと、すべてが「LSP サーバを使えない」に畳まれても
    /// 気づけない（`rules/testing.md`「assert は『落ちうるか』で見る」）。
    #[test]
    fn test_unavailable_of_keeps_each_setup_failure_apart() {
        let reasons = [
            unavailable_of(&SemanticsError::Workspace(WorkspaceError::NoPaths)),
            unavailable_of(&SemanticsError::Document(
                DocumentError::UnreadableExtension {
                    path: PathBuf::from("notes.md"),
                },
            )),
            unavailable_of(&SemanticsError::Client(ClientError::PipesNotWired)),
        ];

        assert_eq!(
            reasons,
            [
                SemanticsUnavailable::WorkspaceRootUndecidable,
                SemanticsUnavailable::DocumentUnopenable,
                SemanticsUnavailable::LspUnusable,
            ]
        );
    }

    /// 正規化できた型シグネチャ。
    fn normalized(text: &str) -> TypeSignatureOutcome {
        normalized_outcome_of(
            &signature_text(text),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        )
    }

    /// 参照元を尋ねて、サーバが答えた形。
    fn answered(outcome: CallerDomainsOutcome) -> AskedCallerDomains {
        AskedCallerDomains::Answered(Ok(outcome))
    }

    /// 呼び出し先を尋ねて、サーバが答えた形。型シグネチャ・参照元の側を見るテストが使う。
    fn callees_that_answered() -> Result<CalleeDomainsOutcome, ClientError> {
        Ok(CalleeDomainsOutcome::NoCallees)
    }

    /// 呼び出し先はサーバが答えた、型シグネチャと参照元の問い合わせの結果。
    fn asked_semantics_answering_callees_of(
        signature_a: Result<TypeSignatureOutcome, ClientError>,
        signature_b: Result<TypeSignatureOutcome, ClientError>,
        callers_a: AskedCallerDomains,
        callers_b: AskedCallerDomains,
    ) -> AskedSemantics {
        asked_semantics_of_outcomes(
            (signature_a, signature_b),
            (callers_a, callers_b),
            (callees_that_answered(), callees_that_answered()),
        )
    }

    #[test]
    fn test_asked_semantics_do_not_call_a_pair_not_unifiable_with_an_unopened_type_name() {
        // 比較に残る型名を開けていないので、綴りのまま比べた結果は答えにならない
        let asked = asked_semantics_answering_callees_of(
            Ok(TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::TypeDefinitionNotProvided,
            }),
            Ok(normalized("function sumOf(amounts: number[]): number")),
            answered(CallerDomainsOutcome::NoReferences),
            answered(CallerDomainsOutcome::NoReferences),
        );

        assert_eq!(
            asked.type_signature_match,
            TypeSignatureMatch::UnopenedTypeName {
                reason: UnopenedReason::TypeDefinitionNotProvided
            }
        );
    }

    #[test]
    fn test_asked_semantics_call_a_pair_not_unifiable_when_both_signatures_were_read() {
        // 対照は上のテスト。どちらも読めていれば、重ならないことを言い切ってよい
        let asked = asked_semantics_answering_callees_of(
            Ok(normalized("function totalOf(values: string[]): number")),
            Ok(normalized("function sumOf(amounts: number[]): number")),
            answered(CallerDomainsOutcome::NoReferences),
            answered(CallerDomainsOutcome::NoReferences),
        );

        assert_eq!(asked.type_signature_match, TypeSignatureMatch::NotUnifiable);
    }

    #[test]
    fn test_asked_semantics_do_not_call_a_pair_unifiable_with_a_miscounted_overload_set() {
        // 対照は上のテスト。片側のオーバーロードが揃っていないので、綴り 1 本を
        // 比べた結果は答えにならない。**両側が同じ 1 本でも単一化可能と言わない**
        let asked = asked_semantics_answering_callees_of(
            Ok(TypeSignatureOutcome::OverloadSetMiscounted {
                counted: overload_count(2),
                found: 1,
            }),
            Ok(normalized("function sumOf(amounts: number[]): number")),
            answered(CallerDomainsOutcome::NoReferences),
            answered(CallerDomainsOutcome::NoReferences),
        );

        assert_eq!(
            asked.type_signature_match,
            TypeSignatureMatch::OverloadSetMiscounted {
                counted: overload_count(2),
                found: 1
            }
        );
    }

    #[test]
    fn test_asked_semantics_carry_the_reason_a_type_name_could_not_be_opened() {
        // 対照は 2 つ上のテスト（サーバが提供していない場合）。**サーバは宣言を持っており、
        // 読めないのはこちら側の穴**なので、理由まで運ばないと直す先が入れ替わる
        let asked = asked_semantics_answering_callees_of(
            Ok(TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::UnreadableTypeDefinition,
            }),
            Ok(normalized("function sumOf(amounts: number[]): number")),
            answered(CallerDomainsOutcome::NoReferences),
            answered(CallerDomainsOutcome::NoReferences),
        );

        assert_eq!(
            asked.type_signature_match,
            TypeSignatureMatch::UnopenedTypeName {
                reason: UnopenedReason::UnreadableTypeDefinition
            }
        );
    }

    /// hover は答えたが references が落ちた、4 つの問い合わせの結果。
    fn references_that_failed() -> AskedSemantics {
        asked_semantics_answering_callees_of(
            Ok(normalized("function totalOf(values: number[]): number")),
            Ok(normalized("function sumOf(amounts: number[]): number")),
            AskedCallerDomains::Answered(Err(ClientError::PipesNotWired)),
            answered(CallerDomainsOutcome::NoReferences),
        )
    }

    #[test]
    fn test_asked_semantics_keep_the_type_signature_when_references_fail() {
        // 両方を捨てると、比べ終わっていた型シグネチャが「測れない」に化ける。
        // ドメインが一致するペアなら、そこで REVIEW が EXTRACT-CANDIDATE へ動く
        let asked = references_that_failed();

        assert_eq!(asked.type_signature_match, TypeSignatureMatch::Unifiable);
    }

    #[test]
    fn test_asked_semantics_mark_only_the_caller_domain_when_references_fail() {
        // 対照は上のテスト。落ちた側だけが取れない扱いになり、理由も残る
        let asked = references_that_failed();

        assert_eq!(
            asked.caller_domain_overlap,
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::LspUnusable
            }
        );
        assert!(
            asked.error.is_some(),
            "落ちたことは理由として残る: {:?}",
            asked.error.map(|error| error.to_string())
        );
    }

    /// hover と references は答えたが、callHierarchy が片側で落ちた問い合わせの結果。
    fn callees_that_failed() -> AskedSemantics {
        asked_semantics_of_outcomes(
            (
                Ok(normalized("function totalOf(values: number[]): number")),
                Ok(normalized("function sumOf(amounts: number[]): number")),
            ),
            (
                answered(CallerDomainsOutcome::NoReferences),
                answered(CallerDomainsOutcome::NoReferences),
            ),
            (Err(ClientError::PipesNotWired), callees_that_answered()),
        )
    }

    #[test]
    fn test_asked_semantics_keep_the_other_signals_when_call_hierarchy_fails() {
        // 最後に尋ねる呼び出し先が落ちても、先に取れていた 2 つを「測れない」に化けさせない
        let asked = callees_that_failed();

        assert_eq!(asked.type_signature_match, TypeSignatureMatch::Unifiable);
        assert_eq!(
            asked.caller_domain_overlap,
            CallerDomainOverlap::NoReferences
        );
    }

    #[test]
    fn test_asked_semantics_mark_only_the_callee_domain_when_call_hierarchy_fails() {
        // 対照は上のテスト。落ちた側だけが取れない扱いになり、理由も残る
        let asked = callees_that_failed();

        assert_eq!(
            asked.callee_domain_overlap,
            CalleeDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::LspUnusable
            }
        );
        assert!(
            asked.error.is_some(),
            "落ちたことは理由として残る: {:?}",
            asked.error.map(|error| error.to_string())
        );
    }

    #[test]
    fn test_callee_domain_overlap_of_a_side_calling_only_dependencies_outranks_a_working_server() {
        // 並びの軸は「環境を直しても変わらない理由を先に出す」。待てば変わる側の理由で
        // 覆うと、依存パッケージしか呼ばないチャンクだという案内が消える。
        // **引数を入れ替えても同じ理由が出る**ことも見る
        let only_external_first = callee_domain_overlap_of(
            &CalleeDomainsOutcome::OnlyExternalCallees,
            &CalleeDomainsOutcome::ServerStillWorking,
        );
        let working_first = callee_domain_overlap_of(
            &CalleeDomainsOutcome::ServerStillWorking,
            &CalleeDomainsOutcome::OnlyExternalCallees,
        );

        assert_eq!(
            only_external_first,
            CalleeDomainOverlap::OnlyExternalCallees
        );
        assert_eq!(working_first, only_external_first);
    }

    #[test]
    fn test_import_overlap_of_a_rebound_side_and_an_unreadable_side_reports_the_unreadable_one() {
        // 両側とも測れないとき、**次にすることが多いほうの理由**を出す。
        // 綴りが曖昧なのは利用者のコードがそうだという話だが、読み取れなかったのは
        // dryguard 側の穴で、そちらのほうが直す先を指している
        let rebound = chunk_of(
            "src/billing/a.ts",
            2,
            "function require(name: string): number {\n  return name.length;\n}\n",
        );
        let unreadable = chunk_of(
            "src/inventory/b.ts",
            2,
            "export function load(name: string): unknown {\n  return require(`./${name}`);\n}\n",
        );

        assert_eq!(
            import_overlap_of(&rebound, &unreadable),
            ImportOverlap::Unavailable(ImportsUnavailable::UnreadableDeclaration {
                line: LineNumber::from_index(1)
            })
        );
    }

    #[test]
    fn test_import_overlap_of_a_rebound_side_and_a_declarationless_side_reports_the_rebound_one() {
        // 対照。宣言が無いのは「そういうファイル」で、次にすることが一番少ない
        let rebound = chunk_of(
            "src/billing/a.ts",
            2,
            "function require(name: string): number {\n  return name.length;\n}\n",
        );
        let declarationless = chunk_of(
            "src/inventory/b.ts",
            1,
            "export function total(rows: number[]): number {\n  return rows.length;\n}\n",
        );

        assert_eq!(
            import_overlap_of(&rebound, &declarationless),
            ImportOverlap::Unavailable(ImportsUnavailable::ReboundSpelling)
        );
    }

    /// ファイルを読まずにチャンクを作る。
    ///
    /// `Chunk::find_enclosing` は構文木を引数で受けるので、実ファイルが要るのは
    /// 読み込みまで。ここで見たいのは読み込みの後ろにあるシグナルの測り方なので、
    /// パスは位置の材料としてだけ渡す。
    fn chunk_of(path: &str, number: usize, source: &str) -> Chunk {
        let location = Location::new(PathBuf::from(path), line(number));
        let tree = SyntaxTree::from_source(source, Grammar::TypeScript)
            .expect("テストが渡すソースは木にできる");

        Chunk::find_enclosing(&location, &tree).expect("テストが渡す位置は関数の中を指している")
    }

    const WITH_IMPORT: &str = "import { pad } from \"./pad\";\n\
                               export function format(value: number): string {\n\
                               \x20 return pad(value);\n\
                               }\n";

    const WITHOUT_IMPORT: &str = "export function format(value: number): string {\n\
                                  \x20 return String(value);\n\
                                  }\n";

    #[test]
    fn test_signals_of_two_chunks_depending_on_the_same_module_measure_a_total_overlap() {
        let chunk_a = chunk_of("src/utils/format.ts", 2, WITH_IMPORT);
        let chunk_b = chunk_of("src/utils/render.ts", 2, WITH_IMPORT);

        let signals = signals_of(&chunk_a, &chunk_b);

        assert_eq!(
            signals.import_overlap(),
            ImportOverlap::Measured(measured(1.0))
        );
    }

    #[test]
    fn test_signals_of_a_chunk_whose_file_has_no_import_cannot_measure_the_overlap() {
        // 対照は上のテスト。同じ測り方で片方だけ import を外している
        let chunk_a = chunk_of("src/utils/format.ts", 2, WITH_IMPORT);
        let chunk_b = chunk_of("src/utils/render.ts", 1, WITHOUT_IMPORT);

        let signals = signals_of(&chunk_a, &chunk_b);

        assert_eq!(
            signals.import_overlap(),
            ImportOverlap::Unavailable(ImportsUnavailable::NoDeclarations)
        );
    }

    #[test]
    fn test_signals_of_two_identical_chunks_measure_a_total_structural_similarity() {
        let chunk_a = chunk_of("src/utils/format.ts", 2, WITH_IMPORT);
        let chunk_b = chunk_of("src/report/format.ts", 2, WITH_IMPORT);

        let signals = signals_of(&chunk_a, &chunk_b);

        assert_eq!(
            signals.structural_similarity(),
            StructuralSimilarity::Measured(measured(1.0))
        );
    }

    #[test]
    fn test_signals_of_two_chunks_in_sibling_directories_measure_both_steps() {
        let chunk_a = chunk_of("src/utils/format.ts", 2, WITH_IMPORT);
        let chunk_b = chunk_of("src/report/format.ts", 2, WITH_IMPORT);

        let signals = signals_of(&chunk_a, &chunk_b);

        let ModuleSeparation::Directories(distance) = signals.module_separation() else {
            panic!("宣言を渡していないので段数で測る");
        };
        assert_eq!(distance.steps(), 2);
    }

    /// 型シグネチャと参照元を尋ねた結果を持つチャンク。呼び出し先はサーバが答えている。
    fn asked(
        type_signature: Result<TypeSignatureOutcome, ClientError>,
        caller_domains: AskedCallerDomains,
    ) -> ChunkSemantics {
        ChunkSemantics::Asked(Box::new(AskedChunkSemantics {
            type_signature,
            caller_domains,
            callee_domains: callees_that_answered(),
        }))
    }

    /// 名前で見分けられる往復の失敗。
    fn failure(name: &str) -> ClientError {
        ClientError::ServerNotFound {
            program: name.to_owned(),
        }
    }

    #[test]
    fn test_type_signature_match_of_a_missing_signature_reader_outranks_a_site_dependent_spelling()
    {
        // 読む側が無いのは言語で決まり、チャンクの形を直しても変わらない。形の理由を先に
        // 出すと、直しても測れないままの案内になる
        let matched = type_signature_match_of(
            &TypeSignatureOutcome::SiteDependentSpelling,
            &TypeSignatureOutcome::NoSignatureReader,
        );
        let swapped = type_signature_match_of(
            &TypeSignatureOutcome::NoSignatureReader,
            &TypeSignatureOutcome::SiteDependentSpelling,
        );

        assert_eq!(matched, TypeSignatureMatch::NoSignatureReader);
        assert_eq!(swapped, TypeSignatureMatch::NoSignatureReader);
    }

    #[test]
    fn test_type_signature_match_of_a_site_dependent_spelling_outranks_a_reason_the_server_can_change()
     {
        // 並びの軸は「環境を直しても変わらない理由を先に出す」。サーバがその位置に型を
        // 持たないのは往復の話だが、綴りが場所に依存するのはチャンクの形そのもの
        let matched = type_signature_match_of(
            &TypeSignatureOutcome::NoTypeThere,
            &TypeSignatureOutcome::SiteDependentSpelling,
        );

        assert_eq!(matched, TypeSignatureMatch::SiteDependentSpelling);
    }

    #[test]
    fn test_type_signature_match_of_a_site_dependent_spelling_outranks_an_unopened_type_name() {
        // 開けなかったのはサーバやファイルの側の話で、直せば変わりうる
        let matched = type_signature_match_of(
            &TypeSignatureOutcome::SiteDependentSpelling,
            &TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite,
            },
        );

        assert_eq!(matched, TypeSignatureMatch::SiteDependentSpelling);
    }

    #[test]
    fn test_type_signature_match_of_an_unsettled_hover_outranks_a_reason_from_a_settled_answer() {
        // 対照は 1 つ上のテスト（形の理由が往復の理由を上回る側）。残りの往復の理由は
        // どれも**サーバが落ち着いた上での答え**なので、落ち着かなかった側を後ろに置くと
        // 「待てば変わる」案内が、待っても変わらない側の文に覆われる
        let matched = type_signature_match_of(
            &TypeSignatureOutcome::NoTypeThere,
            &TypeSignatureOutcome::ServerStillWorking,
        );

        assert_eq!(matched, TypeSignatureMatch::ServerStillWorking);
    }

    #[test]
    fn test_type_signature_match_of_an_unsettled_hover_does_not_outrank_a_site_dependent_spelling()
    {
        // 対照は 1 つ上のテスト。落ち着きを待っても綴りが場所に依存することは変わらないので、
        // **環境を直しても変わらない理由**のほうを先に出す
        let matched = type_signature_match_of(
            &TypeSignatureOutcome::ServerStillWorking,
            &TypeSignatureOutcome::SiteDependentSpelling,
        );

        assert_eq!(matched, TypeSignatureMatch::SiteDependentSpelling);
    }

    #[test]
    fn test_type_signature_match_of_two_untraced_reasons_does_not_depend_on_the_pair_order() {
        // 両側が別の理由で「尋ねていない」に倒れた形。受け取った順で決めると、
        // **`compare` の引数を入れ替えただけで案内が変わる**。確かめてある側
        // （注釈が無いと構文木から分かっている）を、確かめられていない側で覆わない
        let omitted_first = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
        );
        let no_record_first = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation,
            },
        );

        assert_eq!(
            omitted_first,
            TypeSignatureMatch::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
        assert_eq!(
            no_record_first, omitted_first,
            "引数の順を入れ替えても同じ理由が出る"
        );
    }

    #[test]
    fn test_type_signature_match_of_two_unconfirmed_untraced_reasons_keeps_the_unconfirmed_one() {
        // 対照は 1 つ上のテスト。**確かめてある側が無ければ、言い切らないほうが残る。**
        // ここで確かめてある側を出すと、注釈が書かれているチャンクに嘘の案内が出る
        let matched = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
        );

        assert_eq!(
            matched,
            TypeSignatureMatch::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    #[test]
    fn test_type_signature_match_of_unaligned_parameters_and_no_traced_record_keeps_no_traced_record()
     {
        // **1 本の綴りを読む側と同じ並びにする**（`single_outcome_of`）。2 箇所で違う順に
        // すると、同じ 2 つの理由が「1 本の中で重なったか」で違う案内になる
        let unaligned_first = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::UnalignedParameters,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
        );
        let no_record_first = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::UnalignedParameters,
            },
        );

        assert_eq!(
            unaligned_first,
            TypeSignatureMatch::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
        assert_eq!(
            no_record_first, unaligned_first,
            "引数の順を入れ替えても同じ理由が出る"
        );
    }

    #[test]
    fn test_type_signature_match_of_an_omitted_annotation_and_unaligned_parameters_keeps_the_omitted_one()
     {
        // 対照は 1 つ上のテスト。**確かめてある側があれば、そちらが残る**
        let omitted_first = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::UnalignedParameters,
            },
        );
        let unaligned_first = type_signature_match_of(
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::UnalignedParameters,
            },
            &TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation,
            },
        );

        assert_eq!(
            omitted_first,
            TypeSignatureMatch::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
        assert_eq!(
            unaligned_first, omitted_first,
            "引数の順を入れ替えても同じ理由が出る"
        );
    }

    #[test]
    fn test_scan_semantics_report_the_failure_that_was_asked_first() {
        // **例外的に内部の型を直接組み立てる。** 「後ろのチャンクの hover だけが落ち、
        // 先のチャンクの references も落ちる」という往復は、実サーバに起こさせられない。
        // 型シグネチャをすべて送ってから参照元を送る順番（`asked_scan_semantics_of`）が
        // 理由の出し方に効いていることを、ここで固定する
        let semantics = ScanSemantics {
            per_chunk: vec![
                asked(
                    Ok(TypeSignatureOutcome::NoTypeThere),
                    AskedCallerDomains::Answered(Err(failure("later-references"))),
                ),
                asked(
                    Err(failure("earlier-hover")),
                    answered(CallerDomainsOutcome::NoReferences),
                ),
            ],
            setup_error: None,
        };

        let error = semantics.into_error().map(|error| error.to_string());

        assert!(
            error
                .as_deref()
                .is_some_and(|text| text.contains("earlier-hover")),
            "先に送った型シグネチャの失敗が出る: {error:?}"
        );
    }

    #[test]
    fn test_scan_semantics_report_a_caller_domain_failure_when_every_type_signature_answered() {
        // 対照は上のテスト。型シグネチャが 1 つも落ちていなければ、参照元の失敗が出る
        let semantics = ScanSemantics {
            per_chunk: vec![
                asked(
                    Ok(TypeSignatureOutcome::NoTypeThere),
                    AskedCallerDomains::Answered(Err(failure("only-references"))),
                ),
                asked(
                    Ok(TypeSignatureOutcome::NoTypeThere),
                    answered(CallerDomainsOutcome::NoReferences),
                ),
            ],
            setup_error: None,
        };

        let error = semantics.into_error().map(|error| error.to_string());

        assert!(
            error
                .as_deref()
                .is_some_and(|text| text.contains("only-references")),
            "参照元の失敗が出る: {error:?}"
        );
    }

    #[test]
    fn test_scan_semantics_report_a_caller_domain_failure_before_an_earlier_callee_failure() {
        // 参照元をすべて送ってから呼び出し先を送るので、後ろのチャンクの参照元の失敗が
        // 先のチャンクの呼び出し先の失敗より先に起きている
        let semantics = ScanSemantics {
            per_chunk: vec![
                ChunkSemantics::Asked(Box::new(AskedChunkSemantics {
                    type_signature: Ok(TypeSignatureOutcome::NoTypeThere),
                    caller_domains: answered(CallerDomainsOutcome::NoReferences),
                    callee_domains: Err(failure("later-call-hierarchy")),
                })),
                asked(
                    Ok(TypeSignatureOutcome::NoTypeThere),
                    AskedCallerDomains::Answered(Err(failure("earlier-references"))),
                ),
            ],
            setup_error: None,
        };

        let error = semantics.into_error().map(|error| error.to_string());

        assert!(
            error
                .as_deref()
                .is_some_and(|text| text.contains("earlier-references")),
            "先に送った参照元の失敗が出る: {error:?}"
        );
    }

    #[test]
    fn test_scan_semantics_report_a_callee_domain_failure_when_everything_else_answered() {
        // 対照は上のテスト。先に送った問い合わせが 1 つも落ちていなければ、呼び出し先の失敗が出る
        let semantics = ScanSemantics {
            per_chunk: vec![ChunkSemantics::Asked(Box::new(AskedChunkSemantics {
                type_signature: Ok(TypeSignatureOutcome::NoTypeThere),
                caller_domains: answered(CallerDomainsOutcome::NoReferences),
                callee_domains: Err(failure("only-call-hierarchy")),
            }))],
            setup_error: None,
        };

        let error = semantics.into_error().map(|error| error.to_string());

        assert!(
            error
                .as_deref()
                .is_some_and(|text| text.contains("only-call-hierarchy")),
            "呼び出し先の失敗が出る: {error:?}"
        );
    }

    /// 1 つのファイルに関数が 2 つ（1 行目と 5 行目）。
    const TWO_FUNCTIONS: &str = "export function first(value: number): string {\n\
                                 \x20 return String(value);\n\
                                 }\n\
                                 \n\
                                 export function second(value: number): string {\n\
                                 \x20 return String(value + 1);\n\
                                 }\n";

    /// そのファイルから切り出した、指定行を含むチャンクの並び。
    fn scanned_chunks_of(path: &str, lines: &[usize]) -> Vec<ScannedChunk> {
        let source: Arc<str> = Arc::from(TWO_FUNCTIONS);

        lines
            .iter()
            .map(|&number| ScannedChunk {
                chunk: chunk_of(path, number, &source),
                source: Arc::clone(&source),
                declared: None,
                targeted: true,
            })
            .collect()
    }

    #[test]
    fn test_staged_semantics_preopens_only_differing_sources_for_this_server() {
        let path = "tests/fixtures/billing/discount.ts";
        let original = include_str!("../tests/fixtures/billing/discount.ts");
        let changed = original.replace("0.1", "0.2");
        assert_ne!(changed, original);
        assert_eq!(changed.len(), original.len());
        let sources = SourceTree::staged_fixture(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            &[
                (path, changed.as_bytes()),
                (
                    "tests/fixtures/accessors/holder.ts",
                    include_bytes!("../tests/fixtures/accessors/holder.ts"),
                ),
                ("missing.d.ts", b"export type Amount = number;"),
                ("other.rs", b"pub type Amount = u32;"),
                ("unreadable.ts", &[0xff]),
            ],
        );
        let documents = staged_documents_of(&sources, &ServerCommand::typescript());
        assert_eq!(documents.modified.len(), 1);
        assert!(documents.modified[0].path().ends_with(path));
        assert_eq!(documents.modified[0].source(), changed);
        assert_eq!(documents.absent.len(), 1);
        assert!(documents.absent[0].path().ends_with("missing.d.ts"));
        assert_eq!(documents.absent[0].source(), "export type Amount = number;");
    }

    #[test]
    fn test_documents_of_two_chunks_in_one_file_share_one_document() {
        // `SourceDocument` は中身を自分の `String` に持つので、チャンクごとに作ると
        // 1 ファイルから N 個切り出したときに同じ中身が N 本残る
        let chunks = scanned_chunks_of("src/utils/format.ts", &[1, 5]);

        let documents = documents_of(&chunks, &BTreeSet::from([0, 1]))
            .expect("テストが渡すパスは開かせる形にできる");

        assert_eq!(documents.documents.len(), 1, "ファイル 1 つにつき 1 本");
        assert_eq!(
            documents.document_of_chunk,
            vec![0, 0],
            "どちらのチャンクも同じドキュメントを指す"
        );
    }

    #[test]
    fn test_documents_of_chunks_in_separate_files_keep_one_document_each() {
        // 対照は上のテスト。畳みすぎると、別のファイルのチャンクが他人の中身を指す
        let mut chunks = scanned_chunks_of("src/utils/format.ts", &[1]);
        chunks.extend(scanned_chunks_of("src/report/render.ts", &[5]));

        let documents = documents_of(&chunks, &BTreeSet::from([0, 1]))
            .expect("テストが渡すパスは開かせる形にできる");

        assert_eq!(documents.documents.len(), 2, "ファイルごとに 1 本");
        assert_eq!(documents.document_of_chunk, vec![0, 1]);
    }

    /// `tests/fixtures/` 配下のディレクトリ。
    ///
    /// カレントディレクトリではなくマニフェストの位置から組み立てる
    /// （テストの実行位置に依存させない）。
    fn fixture(relative_path: &str) -> PathBuf {
        PathBuf::from(format!(
            "{}/tests/fixtures/{relative_path}",
            env!("CARGO_MANIFEST_DIR")
        ))
    }

    /// 既定の閾値で走査した結果。
    ///
    /// **起動できないサーバを渡す。** 実サーバを要する形にすると、サーバの入っていない
    /// 開発機で結果が変わる（`rules/testing.md`「LSP を要するテストは、飛ばしたことが
    /// 分かる形にする」）。実サーバでの走査は `tests/scan.rs` が `#[ignore]` 付きで見る。
    fn scan_of_fixture(relative_path: &str) -> Scan {
        scan_with_threshold_of_fixture(relative_path, ConfiguredThresholds::default())
    }

    /// 渡した閾値で走査した結果。
    fn scan_with_threshold_of_fixture(
        relative_path: &str,
        thresholds: ConfiguredThresholds,
    ) -> Scan {
        scan_of(
            &fixture(relative_path),
            TestFunctions::Excluded,
            thresholds,
            &DomainDeclarations::default(),
            &missing_server(),
        )
        .expect("フィクスチャのディレクトリは走査できる")
    }

    #[test]
    fn test_scan_of_a_codebase_reports_a_similar_pair_in_separate_domains() {
        let scan = scan_of_fixture("scan");

        let pairs: Vec<String> = scan
            .candidate_pairs()
            .iter()
            .map(|pair| format!("{} <-> {}", pair.location_a(), pair.location_b()))
            .collect();
        assert!(
            pairs
                .iter()
                .any(|pair| pair.contains("billing/discount.ts:3")
                    && pair.contains("inventory/reorder.ts:3")),
            "構造の同じ 2 関数が候補ペアとして出る: {pairs:?}"
        );
    }

    #[test]
    fn test_scan_of_a_codebase_classifies_a_candidate_pair_without_shared_dependencies_as_do_not_extract()
     {
        let scan = scan_of_fixture("scan");

        let verdicts: Vec<Verdict> = scan
            .candidate_pairs()
            .iter()
            .map(|pair| pair.classification().verdict())
            .collect();
        assert!(
            verdicts.contains(&Verdict::DoNotExtract),
            "依存先を共有しない候補ペアに判定が付く: {verdicts:?}"
        );
    }

    #[test]
    fn test_scan_of_a_codebase_does_not_compare_a_function_with_the_one_nested_in_it() {
        // フィクスチャのチャンクは 6 つ（discount / reorder / Badge / makeAdder と
        // その中のアロー / nextSequence）。総当たりなら 15 ペアだが、入れ子の 1 ペアは
        // 比較しない。走査に入る宣言ファイル（rate.d.mts）は本体を持つノードが無いので
        // ここに現れない
        let scan = scan_of_fixture("scan");

        assert_eq!(scan.chunk_count(), 6, "比べたチャンクの数");
        assert_eq!(
            scan.compared_pair_count(),
            14,
            "入れ子の組（makeAdder とその中のアロー）は比べない"
        );
    }

    #[test]
    fn test_scan_of_a_codebase_reads_a_tsx_file_without_losing_its_function() {
        // フィクスチャの src/report/Badge.tsx は JSX を返す。TypeScript の grammar で
        // 読むと関数ごと構文エラーになり、チャンクにならず unchunkable に落ちる
        let scan = scan_of_fixture("scan");

        let unchunkable: Vec<String> = scan.unchunkable().iter().map(Location::to_string).collect();
        assert!(
            unchunkable.is_empty(),
            "JSX を構文エラーとして飛ばしている: {unchunkable:?}"
        );
    }

    #[test]
    fn test_scan_of_a_codebase_counts_the_files_it_walked() {
        let scan = scan_of_fixture("scan");

        assert_eq!(
            scan.file_count(),
            8,
            "除外したディレクトリと TypeScript でないファイルは数えない"
        );
    }

    #[test]
    fn test_scan_of_a_codebase_with_an_unreadable_file_keeps_the_path_and_the_reason() {
        // 対照として同じディレクトリに読めるファイルを 1 つ置いてある。
        // 読めない 1 件で走査全体が止まらないことも、ここで見る
        let scan = scan_of_fixture("scan-skipped");

        let skipped: Vec<String> = scan
            .skipped_files()
            .iter()
            .map(SkippedFile::to_string)
            .collect();
        assert_eq!(skipped.len(), 1, "飛ばしたのは 1 件: {skipped:?}");
        assert!(
            skipped[0].contains("not-utf8.ts"),
            "どのファイルを飛ばしたかが残る: {skipped:?}"
        );
        assert_eq!(
            scan.chunk_count(),
            1,
            "読めたファイルの関数は比べるチャンクに入っている"
        );
    }

    #[test]
    fn test_scan_of_a_codebase_with_a_broken_function_keeps_where_it_could_not_chunk() {
        // 対照は同じディレクトリの sound.ts。壊れた関数だけがチャンクから外れる
        let scan = scan_of_fixture("scan-skipped");

        let unchunkable: Vec<String> = scan.unchunkable().iter().map(Location::to_string).collect();
        assert_eq!(
            unchunkable.len(),
            1,
            "切り出せなかったのは 1 件: {unchunkable:?}"
        );
        assert!(
            unchunkable[0].ends_with("unterminated.ts:1"),
            "どの関数を飛ばしたかが位置で残る: {unchunkable:?}"
        );
    }

    #[test]
    fn test_scan_of_a_missing_directory_reports_the_root_it_was_given() {
        let root = fixture("scan/missing");

        let result = scan_of(
            &root,
            TestFunctions::Excluded,
            ConfiguredThresholds::default(),
            &DomainDeclarations::default(),
            &missing_server(),
        );

        let Err(ScanError::Codebase(CodebaseError::RootNotADirectory { root: reported })) = result
        else {
            panic!("ディレクトリでない根は RootNotADirectory になる");
        };
        assert_eq!(reported, root);
    }

    /// `tests/fixtures/scan` を起点にした宣言で走査した結果。
    fn declared_scan_of_fixture(declared: &[(&str, &[&str])]) -> Result<Scan, ScanError> {
        let root = fixture("scan");

        scan_of(
            &root,
            TestFunctions::Excluded,
            ConfiguredThresholds::default(),
            &declarations_at(&root, declared),
            &missing_server(),
        )
    }

    /// `discount` と `reorder` の組（別々のディレクトリで、依存先を共有しない）。
    fn discount_and_reorder(scan: &Scan) -> &CandidatePair {
        scan.candidate_pairs()
            .iter()
            .find(|pair| {
                pair.location_a()
                    .to_string()
                    .contains("billing/discount.ts")
                    && pair
                        .location_b()
                        .to_string()
                        .contains("inventory/reorder.ts")
            })
            .expect("構造の同じ 2 関数は候補ペアになる")
    }

    #[test]
    fn test_scan_of_files_declared_in_one_domain_does_not_split_them_by_directory() {
        // 対照は `test_scan_of_a_codebase_classifies_...as_do_not_extract`（宣言が無ければ
        // 2 段離れているので DO-NOT-EXTRACT）。宣言が推定に勝つので、別ドメインとは言えなくなる
        let scan = declared_scan_of_fixture(&[(
            "pricing",
            &["src/billing/discount.ts", "src/inventory/reorder.ts"],
        )])
        .expect("宣言は食い違わない");

        let pair = discount_and_reorder(&scan);
        assert_eq!(pair.classification().verdict(), Verdict::Review);
        let module_distance =
            pair.classification()
                .reasons()
                .iter()
                .find_map(|reason| match reason {
                    Reason::ModuleDistance { signal, .. } => Some(signal.clone()),
                    Reason::StructuralSimilarity { .. }
                    | Reason::LeafDivergence { .. }
                    | Reason::ImportOverlap { .. }
                    | Reason::TypeSignatureMatch { .. }
                    | Reason::CallerDomainOverlap { .. }
                    | Reason::CalleeDomainOverlap { .. } => None,
                });
        assert!(
            matches!(module_distance, Some(ModuleSeparation::Declared(ref declared)) if declared.is_same_domain()),
            "段数ではなく宣言で比べる: {module_distance:?}"
        );
    }

    #[test]
    fn test_scan_without_declarations_keeps_the_verdict_by_directory() {
        // 対照は上のテスト。同じ組を宣言なしで走査する
        let scan = declared_scan_of_fixture(&[]).expect("宣言が無ければ食い違わない");

        assert_eq!(
            discount_and_reorder(&scan).classification().verdict(),
            Verdict::DoNotExtract
        );
    }

    #[test]
    fn test_scan_of_a_file_matching_two_declarations_stops_before_classifying() {
        let result = declared_scan_of_fixture(&[
            ("billing", &["src/billing/**"]),
            ("pricing", &["src/**/discount.ts"]),
        ]);

        let Err(ScanError::AmbiguousDomain(ambiguous)) = result else {
            panic!("2 つの宣言に当たるファイルがあれば走査を始めない");
        };
        assert!(
            ambiguous.path().ends_with("src/billing/discount.ts"),
            "どのファイルが当たったかを持つ: {}",
            ambiguous.path().display()
        );
    }

    #[test]
    fn test_measured_pair_of_a_file_matching_two_declarations_stops_before_asking() {
        let root = fixture("scan");
        let pair = chunk_pair_of(
            &Location::new(root.join("src/billing/discount.ts"), line(3)),
            &Location::new(root.join("src/inventory/reorder.ts"), line(3)),
        )
        .expect("フィクスチャの 2 箇所は関数の中");
        let declarations = declarations_at(
            &root,
            &[
                ("billing", &["src/billing/**"]),
                ("pricing", &["src/**/discount.ts"]),
            ],
        );

        let result = measured_pair_of(
            &pair,
            ConfiguredThresholds::default(),
            &declarations,
            &missing_server(),
        );

        assert!(
            result.is_err(),
            "2 つの宣言に当たるファイルの判定を出さない"
        );
    }

    #[test]
    fn test_unreadable_extension_message_lists_every_readable_extension() {
        let error = ChunkPairError::UnreadableExtension {
            location: Location::new(PathBuf::from("src/report/notes.md"), line(1)),
        };

        assert!(
            error
                .to_string()
                .contains("（対応: .ts / .tsx / .mts / .cts / .rs / .java / .swift）"),
            "案内する拡張子が grammar の読める拡張子と揃う: {error}"
        );
    }
}
