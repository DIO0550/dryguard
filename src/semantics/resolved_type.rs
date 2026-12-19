//! シグネチャに書かれた型名を、それが指す型の綴りへ解決する。
//!
//! hover が返す綴りは**ソースに書かれた型名のまま**で、型エイリアスは展開されない
//! （`function applyDiscount(amount: Amount, rate: number): number`）。輸入した名前は
//! 使用側の位置へ hover を送っても `import Amount` としか返らないので、
//! **宣言の場所まで辿ってから尋ね直す**（typescript-language-server 6.0.0 で実測）。
//!
//! ```text
//! 型名の位置 --typeDefinition--> 宣言の場所 --hover--> `type Amount = number`
//! ```
//!
//! **Rust は definition で宣言を辿り、宣言 hover の右辺を Rust の構文で読む。**
//! 型引数の当てはめを支え、引数のないエイリアスの右辺の名前は宣言側ソースから辿る。
//! Self を含む関連型は、直接囲む trait impl の定義と trait の宣言元を照合して開く。
//! 直接囲む impl が別の trait の impl・inherent impl なら、完全修飾形の trait の impl を
//! implementation で集め、型変数に使用側の型を当てはめるだけで対象型と trait 引数が
//! 一致する 1 つを選ぶ。
//!
//! **綴りを読む部分は LSP を呼ばない**ので、サーバが無くても確かめられる
//! (`rules/tdd.md`「`lsp` は『応答を受け取ってから先』を切り出す」)。

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::codebase::SourceTree;
use crate::codebase::source_of;
use crate::lsp::{
    ClientError, DeclarationSite, DeclarationSiteOutcome, HoverOutcome, ImplementationOutcome,
    Session, SignatureText, SourceDocument,
};
use crate::source_position::SourcePosition;
use crate::syntax::java_qualified_name::JavaQualifiedTypeName;
use crate::syntax::rust_callable::{
    RustAliasSource, RustAssociatedDefinition, RustImplBinding, RustImplCandidate, RustImplTarget,
    RustNestedProjection, RustProjectionSource, RustQualifiedProjection, RustTraitDeclaration,
    RustTypeResolution, associated_owner_position_of, primitive_references_of_alias,
    primitive_spelling_of,
};
use crate::syntax::swift_callable::{
    STANDARD_SUGAR_NAMES, SwiftAliasSource, SwiftDeclarationHeader, SwiftDeclarationScope,
    SwiftOpenedType, SwiftTypeFailure, SwiftTypeResolution, generated_declaration_scope,
    type_declarations_of,
};
use crate::syntax::tree::Grammar;
use crate::syntax::type_reference::TypeReference;

mod array_length;
use array_length::evaluated_array_spelling_of;
pub(crate) use array_length::restored_array_spelling_of;

/// 型エイリアスの宣言を導く語。前後の空白ごと見て、`typeof` のような綴りと分ける。
const ALIAS_KEYWORD: &str = "type ";

/// 型エイリアスの右辺を導く印。
///
/// 前後の空白ごと見るのは、関数型の `=>` と分けるため（そちらは `=` の後ろが `>`）。
const ALIAS_MARKER: &str = " = ";

/// 型引数を取る宣言の始まり。
const TYPE_ARGUMENTS_START: char = '<';

/// 型名 1 つと、その宣言が置かれている場所。
///
/// **名前と場所を組で持つ。** 解決した綴りを差し込む先は綴りなので、
/// どの名前についての宣言だったかを落とすと差し込めない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDeclaration {
    name: String,
    site: DeclarationSite,
}

impl TypeDeclaration {
    /// 型名と、その宣言が置かれている場所から作る。
    pub fn new(name: String, site: DeclarationSite) -> Self {
        Self { name, site }
    }

    /// ソースに書かれた型名の綴り。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// その型が宣言されている場所。
    pub fn site(&self) -> &DeclarationSite {
        &self.site
    }
}

/// 型名 1 つと、jdtls の hover が返したその型の完全修飾名。
///
/// **[`TypeDeclaration`] と別の型で持つ。** あちらは宣言の場所を必ず持ち、場所から宣言側の
/// ファイルを開かせる経路（`pipeline`・Rust と Swift のエイリアスの展開）がそれに頼っている。
/// 完全修飾名は**場所を持たない型**（JDK の `java` パッケージの型）の同定で、
/// 同じ集合に入れると、その経路に完全修飾名では起きない枝が生える
/// (`rules/coding.md`「不正な状態を型で表現できなくする」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QualifiedTypeName {
    name: String,
    qualified_name: JavaQualifiedTypeName,
}

impl QualifiedTypeName {
    /// 型名の綴りと、それを同定した完全修飾名から作る。
    pub(crate) fn new(name: String, qualified_name: JavaQualifiedTypeName) -> Self {
        Self {
            name,
            qualified_name,
        }
    }

    /// 型名の綴り。尋ねた側ではソースに書かれた綴り（`java.util.List`）、比べる側では
    /// hover の綴りに残った名前（`List`）。
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// 同定した完全修飾名。
    pub(crate) fn qualified_name(&self) -> &JavaQualifiedTypeName {
        &self.qualified_name
    }
}

/// 型名から、解決後の綴り・宣言の識別子への対応。
///
/// **TypeScript に入るのは型エイリアスだけ。** `interface` / `class` / `enum` は hover が
/// `interface User` としか返さず、置き換える先の綴りが無い。それらは綴りのまま
/// 比較へ進むので、**同じ局所名で別の型を指す 2 つを見分けるのは綴りではなく
/// [`TypeDeclaration`] の側**（`semantics::type_signature` が宣言の場所で突き合わせる）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedTypes {
    by_name: HashMap<String, String>,
    rust_types: HashMap<String, RustTypeResolution>,
    /// Swift の具体的な型の宣言の識別子か、`typealias` を開いた右辺。
    swift_types: HashMap<String, SwiftTypeResolution>,
}

impl ResolvedTypes {
    /// 型名と解決後の綴りの組から作る。
    pub fn new(resolutions: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            by_name: resolutions.into_iter().collect(),
            rust_types: HashMap::new(),
            swift_types: HashMap::new(),
        }
    }

    /// Swift の型名とその解決結果の組から作る。
    pub(crate) fn of_swift(
        resolutions: impl IntoIterator<Item = (String, SwiftTypeResolution)>,
    ) -> Self {
        Self {
            swift_types: resolutions.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Swift の型名を辿って解決した答え。
    pub(crate) fn swift_type_of(&self, name: &str) -> Option<&SwiftTypeResolution> {
        self.swift_types.get(name)
    }

    /// Rust の解決結果。具体的な宣言元、開いた右辺、型引数を当てはめるテンプレートを返す。
    pub(crate) fn rust_type_of(&self, name: &str) -> Option<RustTypeResolution> {
        if let Some(alias) = self.rust_types.get(name) {
            return Some(alias.clone());
        }
        self.resolved_of(name)
            .map(|right| RustTypeResolution::Opened(right.to_owned()))
    }

    /// その型名の解決後の綴り。開けていなければ `None`。
    ///
    /// `None` は「エイリアスではなかった」と「開けなかった」の両方で返る。
    /// **分けるのは [`TracedTypeNames::unopened_reason_of`] の側**で、ここは
    /// 差し込む綴りがあるかだけを答える。
    pub fn resolved_of(&self, name: &str) -> Option<&str> {
        self.by_name.get(name).map(String::as_str)
    }
}

/// 型名 1 つを開けなかった理由。
///
/// **1 つにまとめない。** どれなのかで**利用者が次にすることが違う**（サーバを替える /
/// そのファイルをプロジェクトに入れる / そのファイルを読めるようにする /
/// そのチャンクを諦める / dryguard 側の穴）(`rules/coding.md`
/// 「エラー型は原因ごとにバリアントを分ける」)。
///
/// **止まった段ではなく、次にすることで分ける。** typeDefinition の段だけで 3 通りの
/// 対処に分かれるので、段でまとめると直す先が読めなくなる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnopenedReason {
    /// サーバが typeDefinition を提供していない。
    TypeDefinitionNotProvided,
    /// サーバが definition を提供していない。
    ///
    /// **typeDefinition と分ける。** どちらを尋ねるかは言語で決まり、提供していない
    /// 問い合わせの名前が違えば、利用者が確かめるサーバの設定も違う。
    DefinitionNotProvided,
    /// サーバが宣言の場所を答えなかった。
    ///
    /// **宣言が無いとは限らない。** そのファイルをプロジェクトとして見ていないときにも
    /// 空が返る（`lsp::DeclarationSiteOutcome::NoAnswer`）ので、サーバの答えとして読まない。
    NoDeclarationSite,
    /// サーバが definition に宣言の場所を答えなかった。
    ///
    /// Rust では rust-analyzer が rust-src の無い環境で std / core の名前にも空を返す
    /// （1.94.1 で実測）。この理由を使って Rust の利用者に rust-src を案内する。
    /// Swift と Java はそれぞれのサーバに対応する理由へ置き換える。
    NoDefinitionSite,
    /// sourcekit-lsp が definition に宣言の場所を答えなかった。
    NoSwiftDefinitionSite,
    /// Swift の修飾された型名の宣言まで辿れたが、ファイルの直下かを確認できなかった。
    UnknownSwiftDeclarationScope,
    /// jdtls が definition に宣言の場所を答えず、同じ位置の hover から JDK の `java` パッケージの
    /// 完全修飾名も読めなかった。
    ///
    /// **[`UnopenedReason::NoDefinitionSite`] と分ける。** jdtls 1.63.0 はソースの無い型
    /// （JDK・依存ライブラリ）の位置に空を返す（#394 / #517 で実測）。JDK の `java` パッケージの
    /// 型は hover の完全修飾名で同定するので、ここに残るのは依存ライブラリの型と解決できなかった
    /// 型名（hover も空）など。利用者が入れれば済むもの（rust-src）が無いので、Rust の案内を
    /// Java の利用者に出さない。
    NoJavaDefinitionSite,
    /// typeDefinition の宣言の場所は返ったが、パスとして読めない URI だった。
    UnreadableTypeDefinition,
    /// definition の宣言の場所は返ったが、パスとして読めない URI だった。
    UnreadableDefinition,
    /// 宣言のファイルを読めず、サーバに開かせられなかった。
    UnreadableDeclaringDocument,
    /// サーバが宣言の位置に綴りを持たなかった。
    NoSpellingAtDeclaration,
    /// 宣言の位置の hover の応答を `lsp` が読めなかった。
    UnreadableDeclarationHover,
    /// Java の型名の位置の hover の応答を `lsp` が読めなかった。jdtls が definition に空を返した型名を、
    /// 完全修飾名で同定するために尋ねたもの。
    ///
    /// **[`UnopenedReason::UnreadableDeclarationHover`] と分ける。** 尋ねた位置が宣言ではなく
    /// 使用側の型名なので、同じ文で出すと利用者が見る先を取り違える。
    UnreadableTypeNameHover,
    /// 尋ねるたびにサーバが作業を始めるので、宣言の位置の hover・definition・
    /// implementation のどれかの答えが落ち着かなかった。
    ///
    /// **途中の答えを使わない。** 読み込み前の hover は推論された型に `any` を綴り、
    /// definition / implementation はまだ見ていない宣言に空を返す。使うと**開けていない
    /// 型名を開けたことにする**か、**宣言のある名前を宣言が無いことにする**
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    ///
    /// **問い合わせごとに分けない。** どれで落ち着かなくても、利用者が次にすることは
    /// サーバの作業が終わってから走らせ直すことで同じ。
    ServerStillWorking,
    /// サーバが hover を提供していない。
    HoverNotProvided,
    /// 宣言は型エイリアスだが、右辺を差し込める形にできなかった。
    ///
    /// **Swift で開くのは、利用者のソースと sourcekit-lsp の生成インタフェースの最上位にある
    /// `typealias` だけ。** ツールチェーンの `.swiftinterface` の宣言・生成インタフェースの字下げされた
    /// 宣言・右辺を綴らない宣言（`public typealias NSRange`。標準ライブラリの `AnyObject` は
    /// 宣言の場所で比べる）・
    /// 型変数を持ちうる宣言の中の宣言・`where` 節を持つ宣言と、ジェネリックな宣言に型引数を
    /// 当てはめられない使い方（数の不一致・境界を持つ宣言に型変数を当てる・具体的な型の関連型）は
    /// ここに来る（`swift_traced_type_names_of` / `syntax::swift_callable` の `SwiftTypeFailure`）。
    ///
    /// **サーバは右辺を返している。** 開けないのは dryguard 側の都合（型引数の当てはめが
    /// 要るライフタイム・const 引数や未対応の型構文など）なので、開く先が無い `interface` / `class` とは
    /// 分けて出す。
    UnopenableAlias,
    /// 同じ宣言元へ戻る型エイリアスの連鎖か、同じ位置へ戻る関連型 RHS の中の投影の連鎖。
    ///
    /// **投影の循環に別のバリアントを立てない。** rustc はどちらも拒否する形で、利用者が
    /// 次にすること（宣言を直す）も同じ。
    CyclicAlias,
    /// 型エイリアスと関連型の投影を合わせた連鎖の深さ、または展開した右辺の大きさが
    /// 上限に達した。
    AliasExpansionLimit,
    /// 関連型の具体的な impl 定義を一意に選べなかった。
    UnresolvedAssociatedType,
    /// サーバが implementation を提供していない。
    ///
    /// **definition と分ける。** 別の impl の関連型を選ぶのに要る問い合わせで、
    /// 利用者が確かめるサーバの設定が違う。
    ImplementationNotProvided,
    /// サーバが trait の impl を 1 件も返さなかった。
    ///
    /// **impl が無いという答えとして読まない。** プロジェクトの読み込み前にも空が返る
    /// （[`UnopenedReason::NoDeclarationSite`] と同じ理由）。
    NoImplementationSite,
    /// implementation が返した場所がパスとして読めない URI で、
    /// 読めた候補からは impl を選べなかった。
    UnreadableImplementation,
    /// 選んだ関連型の RHS または型引数を展開できなかった。
    UnopenableAssociatedType,
    /// 配列長が未対応の式、無効な演算、または一意に選べない定数だった。
    UnevaluableArrayLength,
    /// 配列長の定数連鎖が同じ宣言へ戻った。
    CyclicArrayLength,
    /// 配列長の値・式・連鎖・評価全体の作業量が上限に達した。
    ArrayLengthEvaluationLimit,
    /// ソースの配列長と hover の型構造・値を対応させられなかった。
    UnmatchedArrayLength,
}

/// 開けなかった型名 1 つと、その理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnopenedTypeName {
    name: String,
    reason: UnopenedReason,
}

impl UnopenedTypeName {
    /// 開けなかった型名と、その理由から作る。
    pub fn new(name: String, reason: UnopenedReason) -> Self {
        Self { name, reason }
    }

    /// ソースに書かれた型名の綴り。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 開けなかった理由。
    pub fn reason(&self) -> UnopenedReason {
        self.reason
    }
}

/// シグネチャに書かれた型名を、宣言まで辿った結果。
///
/// 型名について分かったことを、元の宣言の場所（[`TracedTypeNames::declared`]）・比較用に
/// 解決した答え（[`TracedTypeNames::resolved`]）・開けなかった理由
/// （[`TracedTypeNames::unopened_reason_of`]）として持つ。
///
/// **3 つを 1 つの値で持つ。** 開けた型名は差し込みで綴りから消え、開けなかった型名は
/// 綴りに残る。**比較に残る綴りに現れたのがどちらだったか**を同じ 1 つの入力から引けないと、
/// 開けなかったことを答えに出すかどうかが決められない
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TracedTypeNames {
    declared: Vec<TypeDeclaration>,
    /// 宣言の場所が無く、完全修飾名で同定した型名（Java だけ）。
    qualified: Vec<QualifiedTypeName>,
    resolved: ResolvedTypes,
    unopened: Vec<UnopenedTypeName>,
}

impl TracedTypeNames {
    /// 宣言の場所が取れた型名と、そこで開けなかった型名から作る。
    pub fn new(declared: Vec<TypeDeclaration>, unopened: Vec<UnopenedTypeName>) -> Self {
        Self {
            declared,
            qualified: Vec::new(),
            resolved: ResolvedTypes::default(),
            unopened,
        }
    }

    /// 完全修飾名で同定した型名を足す。
    pub(crate) fn with_qualified(mut self, qualified: Vec<QualifiedTypeName>) -> Self {
        self.qualified.extend(qualified);
        self
    }

    /// 後の段で開けなかった型名を足す。
    pub fn with_unopened(mut self, unopened: Vec<UnopenedTypeName>) -> Self {
        self.unopened.extend(unopened);
        self
    }

    /// 比較用に解決した答えを持たせる。**足すのではなく置き換える**（解決は 1 度だけ）。
    pub fn with_resolved(self, resolved: ResolvedTypes) -> Self {
        Self { resolved, ..self }
    }

    /// 宣言の場所が取れた型名。
    pub fn declared(&self) -> &[TypeDeclaration] {
        &self.declared
    }

    /// 完全修飾名で同定した型名。
    pub(crate) fn qualified(&self) -> &[QualifiedTypeName] {
        &self.qualified
    }

    /// 開けた型名の綴りや、比較用に解決した型名の答え。
    pub fn resolved(&self) -> &ResolvedTypes {
        &self.resolved
    }

    /// 開けなかった型名。
    pub(crate) fn unopened(&self) -> &[UnopenedTypeName] {
        &self.unopened
    }

    /// その型名を開けなかった理由。開けていれば `None`。
    pub fn unopened_reason_of(&self, name: &str) -> Option<UnopenedReason> {
        self.unopened
            .iter()
            .find(|unopened| unopened.name() == name)
            .map(UnopenedTypeName::reason)
    }
}

/// シグネチャに書かれた型名の宣言が、どこにあるかを尋ねる。
///
/// `document` は先に [`Session::open_document`] で開かせておく。`type_references` は
/// `Chunk::type_references` が集めた型名。
///
/// **宣言まで届かなかった型名を、ここでは落とさない。** 落とすかどうかは
/// **比較に残る綴りに現れるか**で決まり、それが分かるのは正規化した後
/// （`semantics::type_signature`）(`rules/architecture.md`
/// 「取れなかったシグナルを既定値で埋めない」)。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
pub fn traced_type_names_of(
    session: &mut Session,
    document: &SourceDocument,
    type_references: &[TypeReference],
) -> Result<TracedTypeNames, ClientError> {
    DeclarationQuery::TypeDefinition.traced_type_names_of(session, document, type_references)
}

/// Rust のシグネチャに書かれた型名・トレイト名の宣言が、どこにあるかを尋ねる。
///
/// 引数と、宣言まで届かなかった型名を落とさないのは [`traced_type_names_of`] と同じ。
///
/// **typeDefinition ではなく definition を尋ねる。** rust-analyzer の typeDefinition は
/// 名前ではなく**その名前が指す型**の宣言を返すので、型エイリアス（`type Amount = u64`）には
/// 空を返し、ジェネリックな型（`Option<User>`）には型引数の宣言まで並べる。definition は
/// 書かれた名前の宣言を 1 件返す（rust-analyzer 1.94.1 と 2026-09-21 版で実測）。
///
/// **宣言 hover の右辺を Rust の構文で読む。** 型引数は使用側で当てはめる。
/// 引数のないエイリアスの右辺の型名は、宣言側ソースの位置から再帰的に辿る。
/// プリミティブ表記も hover で確認し、別の型を指すなら definition で辿る。
/// 非ジェネリック宣言の配列長は元の式を宣言側で評価する。
/// ジェネリック宣言の自由な名前と定数式は `UnopenableAlias` のままにする。
///
/// `cache` は compare / scan の 1 回（= 1 セッション）で共有する宣言側の答え
/// （[`RustDeclarationCache`]）。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
pub(crate) fn rust_traced_type_names_of(
    session: &mut Session,
    document: &SourceDocument,
    type_references: &[TypeReference],
    cache: &mut RustDeclarationCache,
) -> Result<TracedTypeNames, ClientError> {
    let mut resolver = RustTypeResolver::new(session, cache);
    let mut traced = TracedTypeNames::default();
    for reference in type_references {
        let resolution = resolver.reference_of(document, reference)?;
        match resolution {
            Ok(alias) => {
                traced
                    .resolved
                    .rust_types
                    .insert(reference.name().to_owned(), alias);
            }
            Err(reason) => {
                // Why: プリミティブ表記の失敗も、型名として理由を照合する位置に残す。
                traced
                    .resolved
                    .rust_types
                    .insert(reference.name().to_owned(), RustTypeResolution::Unresolved);
                traced
                    .unopened
                    .push(UnopenedTypeName::new(reference.name().to_owned(), reason));
            }
        }
    }
    Ok(traced)
}

/// Swift の型エイリアスの宣言を導く語。sourcekit-lsp は使用位置への hover にこれを綴る
/// （`typealias Amount = Int`。修飾子が付けば `public typealias Cost = Double`。6.4.2 で実測）。
const SWIFT_ALIAS_KEYWORD: &str = "typealias";

/// Swift のインタフェースの拡張子。
const SWIFT_INTERFACE_EXTENSION: &str = "swiftinterface";

/// sourcekit-lsp が生成インタフェースを置くディレクトリの名前
/// （`/tmp/sourcekit-lsp/GeneratedInterfaces/<ハッシュ>/Foundation.swiftinterface`。6.4.2 で実測）。
const SWIFT_GENERATED_INTERFACES_DIRECTORY: &str = "GeneratedInterfaces";

/// 標準ライブラリの生成インタフェースが右辺を綴らずに置く `typealias` のうち、
/// **宣言の場所で比べてよい**もの。
///
/// 右辺が `Builtin` の型で、利用者は `-parse-stdlib` 無しにその型を書けない。標準ライブラリで
/// `Builtin::AnyObject` を直接指す名前は `AnyObject` だけ（Swift 6.4.2 のツールチェーンの
/// `Swift.swiftinterface`）なので、同じ型が別の宣言の場所を持たない。
///
/// **Why not（右辺を綴らない宣言をすべて宣言の場所で比べる）**: `NSRange` = `_NSRange`・
/// `PlaygroundQuickLook` = `_PlaygroundQuickLook` は右辺の型を利用者が直接書けるので、
/// 同じ型を重ならないと答える。一覧に無い宣言は `UnopenableAlias` のまま測れない側に倒れる。
const SWIFT_BUILTIN_ALIAS_NAMES: [&str; 1] = ["AnyObject"];

/// 標準ライブラリのモジュールの名前。インタフェースのファイル名・`.swiftmodule` の名前になる。
const SWIFT_STANDARD_LIBRARY_MODULE: &str = "Swift";

/// compare / scan の間だけ共有する、Swift の型名の使用位置への definition / hover の答え、
/// `typealias` を宣言側で開いた答え、生成インタフェースのファイル名・内容の照合結果。
///
/// **開いた答えは宣言の場所で、使用位置への答えは使用位置で決まるので、どちらもチャンクごとに
/// 尋ね直さない**（`rules/architecture.md`「ファイル単位で決まる答えをチャンク単位で
/// 問い合わせない」）。同じ `typealias` を通る候補チャンクが N 個あると、右辺の型名への
/// definition / hover を N 回往復することになる。
///
/// **開けた答えだけを、その展開が使った段数と一緒に持つ。** 循環と上限の失敗は辿っている
/// 連鎖で決まるので持たない。開けた答えを別の連鎖の途中で使うときは、今の段数と覚えた段数の
/// 和で上限を確かめ直す（尋ねる順で答えが変わらない）。読み込み前の答え
/// （`ServerStillWorking` など）は後のチャンクなら開けうるので、失敗は 1 つも持たない。
///
/// **型名の使用位置への definition と hover の答えも持つ。** メンバーを直接囲む型の名前は
/// 同じ型のメソッドすべての型名に入るので（`syntax::chunk` の `swift_type_references_of`）、
/// 位置ごとに覚えないと、同じ位置を N 個のチャンクが N 回ずつ尋ねる。持つのは宣言の場所と
/// エイリアスかどうかまでで、右辺を開くのは上の `opened` の担当（循環と上限が連鎖で決まるため）。
///
/// **1 つのセッションより長く持たない。** 宣言の場所（生成インタフェースのパスを含む）は
/// サーバに見せたワークスペースで決まる。持ち主は `pipeline`。
#[derive(Debug, Default)]
pub struct SwiftDeclarationCache {
    source_tree: SourceTree,
    sources: HashMap<PathBuf, Result<String, UnopenedReason>>,
    generated_interfaces: SwiftGeneratedInterfaces,
    opened: Vec<(DeclarationSite, SwiftOpenedType, usize)>,
    named_sites: HashMap<SwiftUseSite, SwiftNamedSite>,
    /// 確認できた宣言の位置をファイルごとに持つ。読めないファイルや壊れた木も再解析しない。
    type_declarations: HashMap<PathBuf, HashMap<SourcePosition, SwiftDeclarationHeader>>,
}

/// 型名の使用位置。ドキュメントのパスと、型名の位置と、その綴り。
///
/// **綴りもキーに入れる。** 同じ位置に別の名前を問い合わせたとき、先の名前の答えを流用しない。
type SwiftUseSite = (std::path::PathBuf, SourcePosition, String);

/// 型名の使用位置を definition と hover で尋ねた答え。宣言の場所と、それがエイリアスか。
#[derive(Debug, Clone)]
enum SwiftNamedSite {
    /// エイリアスでない型の宣言（標準ライブラリの省略形の名前を含む）。
    Declared(DeclarationSite),
    /// `typealias` の宣言。右辺はまだ開いていない。
    Alias(DeclarationSite),
}

/// 同じファイル名・内容の生成インタフェースには、セッション内で同じ番号を振る。
/// ファイルの中身は 1 つだけ保持し、同じパスは読み直さない。
#[derive(Debug, Default)]
struct SwiftGeneratedInterfaces {
    by_path: HashMap<PathBuf, Option<Arc<SwiftGeneratedInterface>>>,
    by_file_name: HashMap<OsString, HashMap<Arc<str>, Arc<SwiftGeneratedInterface>>>,
    next_id: usize,
}

#[derive(Debug)]
struct SwiftGeneratedInterface {
    id: usize,
    source: Arc<str>,
    line_starts: Vec<usize>,
}

impl SwiftGeneratedInterface {
    fn new(id: usize, source: Arc<str>) -> Self {
        // 宣言ごとにファイル先頭から行を数え直さない。
        let line_starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(offset, _)| offset + 1))
            .collect();
        Self {
            id,
            source,
            line_starts,
        }
    }

    /// その行の本文（改行を含まない）。行が無ければ `None`。
    fn line_of(&self, position: SourcePosition) -> Option<&str> {
        let start = *self.line_starts.get(position.line().to_index())?;
        self.source[start..].lines().next()
    }

    fn contains_declaration_position(&self, position: SourcePosition) -> bool {
        let Some(line) = self.line_of(position) else {
            return false;
        };
        let mut column = 0;
        for character in line.chars() {
            if column == position.character() {
                return true;
            }
            column += character.len_utf16();
            if column > position.character() {
                return false;
            }
        }
        // 行末や空行、サロゲートペアの途中は宣言の開始位置にしない。
        false
    }
}

impl SwiftGeneratedInterfaces {
    fn interface_of(&mut self, path: &Path, file_name: &OsStr) -> Option<&SwiftGeneratedInterface> {
        self.by_path
            .entry(path.to_owned())
            .or_insert_with(|| {
                let source = source_of(path).ok()?;
                let by_content = self.by_file_name.entry(file_name.to_owned()).or_default();
                // 借用した本文を完全一致で照合し、新しい本文にだけ共有領域を割り当てる。
                if let Some(interface) = by_content.get(source.as_str()) {
                    return Some(Arc::clone(interface));
                }
                let source = Arc::<str>::from(source);
                let interface = Arc::new(SwiftGeneratedInterface::new(
                    self.next_id,
                    Arc::clone(&source),
                ));
                self.next_id += 1;
                by_content.insert(source, Arc::clone(&interface));
                Some(interface)
            })
            .as_deref()
    }
}

/// 実測した `sourcekit-lsp/GeneratedInterfaces/<10 進数>/<Module>.swiftinterface` の形だけを
/// 扱う。一時ディレクトリの起点は OS や環境で変わるので問わない。
fn swift_generated_interface_file_name_of(path: &Path) -> Option<&OsStr> {
    if path.extension()? != SWIFT_INTERFACE_EXTENSION {
        return None;
    }
    let hash_dir = path.parent()?;
    let hash = hash_dir.file_name()?.to_str()?;
    let generated_dir = hash_dir.parent()?;
    if hash.is_empty()
        || !hash.bytes().all(|byte| byte.is_ascii_digit())
        || generated_dir.file_name()? != SWIFT_GENERATED_INTERFACES_DIRECTORY
        || generated_dir.parent()?.file_name()? != "sourcekit-lsp"
    {
        return None;
    }
    path.file_name()
}

impl SwiftDeclarationCache {
    pub(crate) fn new(source_tree: SourceTree) -> Self {
        Self {
            source_tree,
            ..Self::default()
        }
    }

    /// 宣言側のソース。読めなければその理由（何度尋ねても同じなので覚える）。
    fn source_of(&mut self, path: &Path) -> Result<String, UnopenedReason> {
        if let Some(file_name) = swift_generated_interface_file_name_of(path) {
            return self
                .generated_interfaces
                .interface_of(path, file_name)
                .map(|interface| interface.source.to_string())
                .ok_or(UnopenedReason::UnreadableDeclaringDocument);
        }
        self.sources
            .entry(path.to_owned())
            .or_insert_with(|| {
                self.source_tree
                    .semantic_source_of(path)
                    .map_err(|_| UnopenedReason::UnreadableDeclaringDocument)
            })
            .clone()
    }

    /// その場所が、標準ライブラリの生成インタフェースで右辺を綴らずに置かれた
    /// [`SWIFT_BUILTIN_ALIAS_NAMES`] の `typealias` の宣言か。
    ///
    /// **宣言の行で見る。使用側の綴りでは見ない。** `typealias MyObject = AnyObject` の右辺から
    /// 辿っても同じ判定に入り、利用者が同じ名前を宣言し直した型（`Local.AnyObject`）は
    /// 標準ライブラリの場所を指さないので当たらない。
    ///
    /// **生成インタフェースに限り、ファイルの先頭は数えない。** 宣言の代わりに先頭を返すことがあり
    /// （6.4.2）、ツールチェーンのインタフェースは右辺を綴るので、どちらも同じ宣言の証拠にならない。
    /// 本文は生成インタフェースの共有領域から行だけを借りる（宣言のたびに複製しない）。
    fn is_builtin_alias_site(&mut self, site: &DeclarationSite) -> bool {
        let position = site.position();
        let at_start = position.line().to_index() == 0 && position.character() == 0;
        let standard_declaration = is_swift_standard_library_site(site) && !at_start;
        if !standard_declaration {
            return false;
        }
        let path = site.path();
        let Some(file_name) = swift_generated_interface_file_name_of(path) else {
            return false;
        };
        // 行の外の列は宣言の位置にしない。同じ行を別の列で指した 2 つが別の識別子になる
        self.generated_interfaces
            .interface_of(path, file_name)
            .filter(|interface| interface.contains_declaration_position(position))
            .and_then(|interface| interface.line_of(position))
            .is_some_and(is_builtin_alias_declaration)
    }

    /// その宣言の場所を Swift の型シグネチャで比較する答えにする。
    ///
    /// sourcekit-lsp は尋ねたドキュメントごとに生成先を変える。標準ライブラリは従来どおり
    /// ファイル名と位置で持つ。それ以外は **ファイル名と内容の一致**が確認できたときだけ
    /// 生成先を無視する。行の範囲外や文字の途中にある位置も、同じ宣言の証拠にしない。
    pub(crate) fn declared_resolution_of(&mut self, site: &DeclarationSite) -> SwiftTypeResolution {
        let path = site.path();
        let position = site.position();
        let standard = is_swift_standard_library_site(site);
        // 宣言の代わりに生成ファイルの先頭を返すことがある（6.4.2）。同じ型の証拠にしない。
        let at_start = position.line().to_index() == 0 && position.character() == 0;
        let generated = if at_start {
            None
        } else {
            swift_generated_interface_file_name_of(path)
                .and_then(|name| self.generated_interfaces.interface_of(path, name))
                .filter(|interface| interface.contains_declaration_position(position))
        };
        // 標準ライブラリも入れ子（String.Index など）の判別には生成行を使う。
        // 宣言自体の識別には、生成先や本文の差を持ち込まない。
        let identity = match generated.filter(|_| !standard) {
            Some(interface) => format!(
                "@swift-interface({}, {}, {})",
                interface.id,
                position.line(),
                position.character()
            ),
            None => {
                let path = match path.file_name() {
                    Some(file_name) if standard => Path::new(file_name),
                    _ => path,
                };
                format!(
                    "@type({path:?}, {}, {})",
                    position.line(),
                    position.character()
                )
            }
        };
        let declaration = match generated {
            Some(interface) => interface
                .line_of(position)
                .map(|line| generated_declaration_scope(line, position.character()))
                .unwrap_or(SwiftDeclarationScope::Unknown)
                .into(),
            None if standard || at_start => SwiftDeclarationScope::Unknown.into(),
            None => self.source_declaration(path, position),
        };
        SwiftTypeResolution::Declared {
            identity,
            standard,
            declaration,
        }
    }

    /// 生成インタフェース以外の `.swiftinterface` には字下げの規則を適用できない。
    fn source_declaration(
        &mut self,
        path: &Path,
        position: SourcePosition,
    ) -> SwiftDeclarationHeader {
        if path
            .extension()
            .is_some_and(|extension| extension == SWIFT_INTERFACE_EXTENSION)
        {
            return SwiftDeclarationScope::Unknown.into();
        }
        if !self.type_declarations.contains_key(path) {
            let declarations = self
                .source_of(path)
                .map(|source| type_declarations_of(&source))
                .unwrap_or_default();
            self.type_declarations.insert(path.to_owned(), declarations);
        }
        self.type_declarations
            .get(path)
            .and_then(|declarations| declarations.get(&position))
            .cloned()
            .unwrap_or_else(|| SwiftDeclarationScope::Unknown.into())
    }
}

/// Swift のシグネチャに書かれた型名の宣言が、どこにあるかを尋ねる。
///
/// **definition で辿る。** sourcekit-lsp の typeDefinition は型名の位置にも `null` を返す
/// （6.4.2 で実測。#406）。
///
/// **辿った先が型エイリアスなら、右辺を開く**（[`SwiftAliasOpener`]）。見分けるのは
/// **使用位置への hover**で、エイリアスでない型の宣言のファイルを開かせずに済む。開けなければ
/// その理由で返す。宣言の場所のまま比べると `Amount`（= `Int`）と `Int` が「重ならないと
/// 確かめた」答えになる（`rules/architecture.md`「どこまでを「取れなかった」に数えるか」）。
/// 開いた名前は宣言の場所の一覧にも残す（辿った記録があることを答えるため）。
///
/// **右辺を綴らない標準ライブラリの `AnyObject` は開かずに宣言の場所で比べる**
/// （[`SWIFT_BUILTIN_ALIAS_NAMES`]）。右辺の `Builtin` の型は利用者には書けない。
///
/// **標準ライブラリの省略形の名前は、エイリアスかを見る前に通す。** `Void` は標準ライブラリの
/// `typealias Void = ()` で、省略形として開いた形と右辺を開いた形は同じ `()` になる。先に通せば
/// `-> Void` のたびに hover と生成インタフェースの読み込みを往復せずに済む。省略形を開くのは
/// `syntax::swift_callable`。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
pub(crate) fn swift_traced_type_names_of(
    session: &mut Session,
    cache: &mut SwiftDeclarationCache,
    document: &SourceDocument,
    type_references: &[TypeReference],
) -> Result<TracedTypeNames, ClientError> {
    let mut declared = Vec::new();
    let mut resolved = HashMap::new();
    let mut unopened = Vec::new();
    let mut opener = SwiftAliasOpener {
        session,
        cache,
        active: Vec::new(),
    };

    for reference in type_references {
        let name = reference.name().to_owned();
        let (site, resolution) = match opener.traced_at(document, reference)? {
            Ok(SwiftTraced::Declared(site)) => {
                let resolution = opener.cache.declared_resolution_of(&site);
                (site, resolution)
            }
            Ok(SwiftTraced::Opened(site, right, _)) => (site, SwiftTypeResolution::Opened(right)),
            Err(reason) => {
                unopened.push(UnopenedTypeName::new(name, reason));
                continue;
            }
        };
        resolved.insert(name.clone(), resolution);
        declared.push(TypeDeclaration::new(name, site));
    }

    Ok(TracedTypeNames::new(declared, unopened).with_resolved(ResolvedTypes::of_swift(resolved)))
}

/// Swift の型名 1 つを辿った答え。
enum SwiftTraced {
    /// 宣言の場所で比べる型の宣言。エイリアスでない型か、右辺を綴らない標準ライブラリの
    /// `typealias`（[`SWIFT_BUILTIN_ALIAS_NAMES`]）。
    Declared(DeclarationSite),
    /// 開いた `typealias` の宣言と、その右辺と、展開に使った段数（この宣言を含む）。
    Opened(DeclarationSite, SwiftOpenedType, usize),
}

/// 右辺の型名ごとの答えと、展開に使った段数。
type SwiftRightSide = (HashMap<String, SwiftTypeResolution>, usize);

/// 1 チャンクの Swift の型名を宣言まで辿り、`typealias` を開く手順。
///
/// **展開中の連鎖（`active`）だけはチャンクの中に閉じる。** 循環と上限はその連鎖の中でだけ
/// 意味を持つ（Rust の型名解決と同じ）。
struct SwiftAliasOpener<'session> {
    session: &'session mut Session,
    cache: &'session mut SwiftDeclarationCache,
    active: Vec<DeclarationSite>,
}

impl SwiftAliasOpener<'_> {
    /// `document` の中の型名 1 つを辿る。開けなければその理由。
    ///
    /// # Errors
    ///
    /// definition / hover / didOpen の往復が失敗したとき。
    fn traced_at(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
    ) -> Result<Result<SwiftTraced, UnopenedReason>, ClientError> {
        match self.named_site_at(document, reference)? {
            Ok(SwiftNamedSite::Declared(site)) => Ok(Ok(SwiftTraced::Declared(site))),
            Ok(SwiftNamedSite::Alias(site)) if self.cache.is_builtin_alias_site(&site) => {
                Ok(Ok(SwiftTraced::Declared(site)))
            }
            Ok(SwiftNamedSite::Alias(site)) => Ok(self
                .opened_at(&site)?
                .map(|(right, depth)| SwiftTraced::Opened(site, right, depth))),
            Err(reason) => Ok(Err(reason)),
        }
    }

    /// `document` の中の型名 1 つが宣言された場所と、それがエイリアスか。
    /// 同じ使用位置を尋ねた答えを覚えていれば、尋ねずにそれを返す。
    ///
    /// **覚えるのは、尋ねた問い合わせがすべて答えたときだけ**（標準ライブラリの省略形の名前は
    /// hover を尋ねないので、definition が答えれば覚える）。答えが無かった（`ServerStillWorking`
    /// など）のは後のチャンクなら答えうるので、覚えると読み込み前の答えをセッションの終わりまで
    /// 持ち越す（`opened` が失敗を持たないのと同じ理由）。
    ///
    /// # Errors
    ///
    /// definition / hover の往復が失敗したとき。
    fn named_site_at(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
    ) -> Result<Result<SwiftNamedSite, UnopenedReason>, ClientError> {
        let use_site = (
            document.path().to_owned(),
            reference.position(),
            reference.name().to_owned(),
        );
        if let Some(named) = self.cache.named_sites.get(&use_site) {
            return Ok(Ok(named.clone()));
        }
        let named = match self.asked_named_site_at(document, reference)? {
            Ok(named) => named,
            Err(reason) => return Ok(Err(reason)),
        };
        self.cache.named_sites.insert(use_site, named.clone());
        Ok(Ok(named))
    }

    /// `document` の中の型名 1 つを、definition と hover で尋ねる。
    ///
    /// # Errors
    ///
    /// definition / hover の往復が失敗したとき。
    fn asked_named_site_at(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
    ) -> Result<Result<SwiftNamedSite, UnopenedReason>, ClientError> {
        let site = match DeclarationQuery::Definition.site_of(
            self.session,
            document,
            reference.position(),
        )? {
            Ok(site) => site,
            Err(UnopenedReason::NoDefinitionSite) => {
                return Ok(Err(UnopenedReason::NoSwiftDefinitionSite));
            }
            Err(reason) => return Ok(Err(reason)),
        };

        let standard_sugar = is_swift_standard_library_site(&site)
            && STANDARD_SUGAR_NAMES.contains(&swift_last_segment_of(reference.name()));
        if standard_sugar {
            return Ok(Ok(SwiftNamedSite::Declared(site)));
        }

        Ok(
            match swift_alias_check_of(self.session.hover(document, reference.position())?) {
                Ok(false) => Ok(SwiftNamedSite::Declared(site)),
                Ok(true) => Ok(SwiftNamedSite::Alias(site)),
                Err(reason) => Err(reason),
            },
        )
    }

    /// その場所に宣言された `typealias` を開いた右辺と、展開に使った段数。
    ///
    /// # Errors
    ///
    /// definition / hover / didOpen の往復が失敗したとき。
    fn opened_at(
        &mut self,
        site: &DeclarationSite,
    ) -> Result<Result<(SwiftOpenedType, usize), UnopenedReason>, ClientError> {
        if self.active.contains(site) {
            return Ok(Err(UnopenedReason::CyclicAlias));
        }
        if let Some((_, right, depth)) =
            self.cache.opened.iter().find(|(cached, ..)| cached == site)
        {
            if exceeds_alias_depth(self.active.len(), *depth) {
                return Ok(Err(UnopenedReason::AliasExpansionLimit));
            }
            return Ok(Ok((right.clone(), *depth)));
        }
        if exceeds_alias_depth(self.active.len(), 1) {
            return Ok(Err(UnopenedReason::AliasExpansionLimit));
        }
        let source = match self.cache.source_of(site.path()) {
            Ok(source) => source,
            Err(reason) => return Ok(Err(reason)),
        };
        let Some(alias) = swift_alias_source_of(site, &source) else {
            return Ok(Err(UnopenedReason::UnopenableAlias));
        };
        // 拡張子では作らない。生成インタフェース（`.swiftinterface`）も Swift として開かせる
        let Ok(declaring) = SourceDocument::with_grammar(site.path(), source, Grammar::Swift)
        else {
            return Ok(Err(UnopenedReason::UnreadableDeclaringDocument));
        };
        self.session.open_document(&declaring)?;

        self.active.push(site.clone());
        let resolutions = self.right_side_resolutions_of(&declaring, &alias);
        self.active.pop();
        let (resolutions, depth) = match resolutions? {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };

        let right = match alias.opened_with(&|name| resolutions.get(name).cloned()) {
            Ok(right) => right,
            Err(failure) => return Ok(Err(swift_type_reason_of(failure))),
        };
        self.cache.opened.push((site.clone(), right.clone(), depth));
        Ok(Ok((right, depth)))
    }

    /// 右辺の型名を**宣言側の位置から**辿った答えと、展開に使った段数（この宣言を含む）。
    /// 1 つでも辿れなければ、最初の理由。
    ///
    /// # Errors
    ///
    /// definition / hover / didOpen の往復が失敗したとき。
    fn right_side_resolutions_of(
        &mut self,
        declaring: &SourceDocument,
        alias: &SwiftAliasSource,
    ) -> Result<Result<SwiftRightSide, UnopenedReason>, ClientError> {
        let mut resolutions = HashMap::new();
        let mut depth = 1;
        for reference in alias.references() {
            let resolution = match self.traced_at(declaring, reference)? {
                Ok(SwiftTraced::Declared(site)) => self.cache.declared_resolution_of(&site),
                Ok(SwiftTraced::Opened(_, right, inner)) => {
                    depth = depth.max(inner + 1);
                    SwiftTypeResolution::Opened(right)
                }
                Err(reason) => return Ok(Err(reason)),
            };
            resolutions.insert(reference.name().to_owned(), resolution);
        }
        Ok(Ok((resolutions, depth)))
    }
}

/// 宣言の場所 `site` にある `typealias` を、宣言側のソース `source` から読む。
///
/// `None`: その位置に開ける `typealias` が無いとき、**sourcekit-lsp の生成インタフェース以外の
/// `.swiftinterface`**（ツールチェーンが持つインタフェース）にあるとき。
///
/// **Why not（ツールチェーンのインタフェースも読む）**: 右辺をモジュールで修飾して書く
/// （`Swift::Decodable`）ので、直接書いた `Decodable` と綴りが食い違い、重ならない答えになる。
fn swift_alias_source_of(site: &DeclarationSite, source: &str) -> Option<SwiftAliasSource> {
    let path = site.path();
    let interface = path
        .extension()
        .is_some_and(|extension| extension == SWIFT_INTERFACE_EXTENSION);
    if !interface {
        return SwiftAliasSource::from_source(source, site.position());
    }
    let generated = path
        .components()
        .any(|component| component.as_os_str() == SWIFT_GENERATED_INTERFACES_DIRECTORY);
    if !generated {
        return None;
    }
    SwiftAliasSource::from_generated_interface(source, site.position())
}

/// 宣言の行が、右辺を綴らない [`SWIFT_BUILTIN_ALIAS_NAMES`] の `typealias` か
/// （`public typealias AnyObject`）。
fn is_builtin_alias_declaration(line: &str) -> bool {
    match line.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["public", keyword, name] => {
            *keyword == SWIFT_ALIAS_KEYWORD && SWIFT_BUILTIN_ALIAS_NAMES.contains(name)
        }
        _ => false,
    }
}

/// Swift の型名を比較できる形に直せなかったわけを、利用者に出す理由へ直す。
pub(crate) fn swift_type_reason_of(failure: SwiftTypeFailure) -> UnopenedReason {
    match failure {
        SwiftTypeFailure::UnknownDeclarationScope => UnopenedReason::UnknownSwiftDeclarationScope,
        SwiftTypeFailure::Unopenable => UnopenedReason::UnopenableAlias,
        SwiftTypeFailure::ExpansionLimit => UnopenedReason::AliasExpansionLimit,
    }
}

/// 辿っている連鎖（`chain` 段）の先で `depth` 段の展開を使うと、上限を超えるか。
///
/// **開き直すときもキャッシュを使うときも、これ 1 つで決める。** 2 つの判定がずれると、
/// 同じ連鎖が尋ねた順で開けたり開けなかったりする。
fn exceeds_alias_depth(chain: usize, depth: usize) -> bool {
    chain + depth > MAXIMUM_ALIAS_DEPTH
}

/// 使用位置への hover が型エイリアスを綴ったか。綴りが取れなければその理由。
///
/// **修飾子の後ろの語で見る。** sourcekit-lsp は宣言の修飾子ごと綴る
/// （`public typealias Cost = Double`）。先頭だけを見ると、修飾子の付いたエイリアスを
/// エイリアスでないと読み、宣言の場所のまま比べる。
///
/// **綴りが取れなければ、エイリアスでないとは言わない。** 確かめていないものを
/// 「エイリアスでなかった」として宣言の場所で比べると、確かめなかったことを答えにする。
fn swift_alias_check_of(hover: HoverOutcome) -> Result<bool, UnopenedReason> {
    match hover {
        HoverOutcome::Answered(text) => Ok(is_swift_alias_spelling(text.as_str())),
        HoverOutcome::NoAnswer => Err(UnopenedReason::NoSpellingAtDeclaration),
        HoverOutcome::Unreadable => Err(UnopenedReason::UnreadableDeclarationHover),
        HoverOutcome::ServerStillWorking => Err(UnopenedReason::ServerStillWorking),
        HoverOutcome::NotSupported => Err(UnopenedReason::HoverNotProvided),
    }
}

/// hover の綴りが `typealias` の宣言か。先頭の行の、宣言の名前より前（`=` より前の語）に
/// `typealias` があるかで見る（後ろの行に doc の本文が続いても、その中の語を拾わない）。
fn is_swift_alias_spelling(text: &str) -> bool {
    text.lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .take_while(|word| !word.contains('='))
        .any(|word| word == SWIFT_ALIAS_KEYWORD)
}

/// Java のシグネチャに書かれた型名の宣言が、どこにあるかを尋ねる。
///
/// **definition で辿る。** jdtls 1.63.0 の typeDefinition は型名の位置にも結果を持たない応答を
/// 返す（#394 で実測）。**Java にエイリアスは無い**ので、辿った宣言の場所でそのまま比べる。
///
/// **JDK の `java` パッケージの型は完全修飾名で同定する。** jdtls はソースの無い型の位置の
/// definition に空を返すが、同じ位置の hover には `java.util.Map<String, Total>` の形で
/// 完全修飾名を返す（#517 で実測）。hover を尋ねるのは **definition が空だった型名だけ** —
/// 場所が返った型を名前で比べると、別々のプロジェクトの同じ完全修飾名を同じ型と答える。
/// `java` パッケージに限る理由は `syntax::java_qualified_name` の module doc。
///
/// 完全修飾名を読めなければ [`UnopenedReason::NoJavaDefinitionSite`] で「測れない」に倒れる
/// （依存ライブラリの型・解決できなかった型名。後者の hover は空。#517 で実測）。
/// 綴りのまま比べると、宣言の場所が付かないまま綴りが一致して単一化可能に出る。
///
/// **答えをキャッシュしない。** hover を送る位置はチャンクの引数・戻り値の型名ごとに違う。
/// 同じクラスのメソッドすべてで同じ位置になるのは囲む型の名前だが、それはソースのある型なので
/// definition が場所を返し、hover は送らない。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
pub(crate) fn java_traced_type_names_of(
    session: &mut Session,
    document: &SourceDocument,
    type_references: &[TypeReference],
) -> Result<TracedTypeNames, ClientError> {
    let mut declared = Vec::new();
    let mut qualified = Vec::new();
    let mut unopened = Vec::new();

    for reference in type_references {
        let name = reference.name().to_owned();
        let reason =
            match DeclarationQuery::Definition.site_of(session, document, reference.position())? {
                Ok(site) => {
                    declared.push(TypeDeclaration::new(name, site));
                    continue;
                }
                Err(reason) => reason,
            };
        if reason != UnopenedReason::NoDefinitionSite {
            unopened.push(UnopenedTypeName::new(name, java_reason_of(reason)));
            continue;
        }
        let hover = session.hover(document, reference.position())?;
        match java_qualified_name_of(&hover, &name) {
            Ok(qualified_name) => qualified.push(QualifiedTypeName::new(name, qualified_name)),
            Err(reason) => unopened.push(UnopenedTypeName::new(name, reason)),
        }
    }

    Ok(TracedTypeNames::new(declared, unopened).with_qualified(qualified))
}

/// 型名の位置の hover が答えた完全修飾名。`written` はソースに書かれたその型名。
///
/// # Errors
///
/// 答えが空か、綴りを完全修飾名として読めなければ [`UnopenedReason::NoJavaDefinitionSite`]。
/// サーバが作業中・hover を提供しない・応答を読めないときは、それぞれの理由
/// （利用者が次にすること — 走らせ直す / サーバを替える — が違うので畳まない）。
fn java_qualified_name_of(
    hover: &HoverOutcome,
    written: &str,
) -> Result<JavaQualifiedTypeName, UnopenedReason> {
    match hover {
        HoverOutcome::Answered(text) => JavaQualifiedTypeName::from_hover(text.as_str(), written)
            .ok_or(UnopenedReason::NoJavaDefinitionSite),
        HoverOutcome::NoAnswer => Err(UnopenedReason::NoJavaDefinitionSite),
        HoverOutcome::Unreadable => Err(UnopenedReason::UnreadableTypeNameHover),
        HoverOutcome::ServerStillWorking => Err(UnopenedReason::ServerStillWorking),
        HoverOutcome::NotSupported => Err(UnopenedReason::HoverNotProvided),
    }
}

/// definition の理由を、Java の利用者に出す理由へ直す。空の答えだけを分ける。
fn java_reason_of(reason: UnopenedReason) -> UnopenedReason {
    match reason {
        UnopenedReason::NoDefinitionSite => UnopenedReason::NoJavaDefinitionSite,
        UnopenedReason::TypeDefinitionNotProvided
        | UnopenedReason::DefinitionNotProvided
        | UnopenedReason::NoDeclarationSite
        | UnopenedReason::NoSwiftDefinitionSite
        | UnopenedReason::UnknownSwiftDeclarationScope
        | UnopenedReason::NoJavaDefinitionSite
        | UnopenedReason::UnreadableTypeDefinition
        | UnopenedReason::UnreadableDefinition
        | UnopenedReason::UnreadableDeclaringDocument
        | UnopenedReason::NoSpellingAtDeclaration
        | UnopenedReason::UnreadableDeclarationHover
        | UnopenedReason::UnreadableTypeNameHover
        | UnopenedReason::ServerStillWorking
        | UnopenedReason::HoverNotProvided
        | UnopenedReason::UnopenableAlias
        | UnopenedReason::CyclicAlias
        | UnopenedReason::AliasExpansionLimit
        | UnopenedReason::UnresolvedAssociatedType
        | UnopenedReason::ImplementationNotProvided
        | UnopenedReason::NoImplementationSite
        | UnopenedReason::UnreadableImplementation
        | UnopenedReason::UnopenableAssociatedType
        | UnopenedReason::UnevaluableArrayLength
        | UnopenedReason::CyclicArrayLength
        | UnopenedReason::ArrayLengthEvaluationLimit
        | UnopenedReason::UnmatchedArrayLength => reason,
    }
}

/// パスで書かれた型名（`Swift.Optional`）の末尾の名前。
fn swift_last_segment_of(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// その宣言の場所が、Swift の標準ライブラリのインタフェースの中にあるか。
///
/// sourcekit-lsp はソースの無いモジュールの宣言を `.swiftinterface` で返す。標準ライブラリなら
/// ファイル名が `Swift.swiftinterface`（生成したインタフェース）か、`Swift.swiftmodule` の下に
/// 置かれる（ツールチェーンのインタフェース）。
///
/// **場所で見分ける。** 利用者のモジュールも `Optional` / `Void` を宣言でき、その宣言は
/// 利用者のソースにあるので、名前だけで標準ライブラリとは言えない。
pub(crate) fn is_swift_standard_library_site(site: &DeclarationSite) -> bool {
    let path = site.path();
    let interface = path
        .extension()
        .is_some_and(|extension| extension == SWIFT_INTERFACE_EXTENSION);
    if !interface {
        return false;
    }
    let generated = path.file_stem().is_some_and(|stem| {
        stem.to_str().is_some_and(|stem| {
            stem == SWIFT_STANDARD_LIBRARY_MODULE
                || stem.starts_with(&format!("{SWIFT_STANDARD_LIBRARY_MODULE}."))
        })
    });
    let module = format!("{SWIFT_STANDARD_LIBRARY_MODULE}.swiftmodule");
    let in_toolchain = path
        .components()
        .any(|component| component.as_os_str() == module.as_str());
    generated || in_toolchain
}

/// 再帰展開できるエイリアスの宣言と、関連型の投影を合わせた数。
/// 循環はこの上限とは別に検出する。
const MAXIMUM_ALIAS_DEPTH: usize = 32;

/// 入れ子の投影の 2 段目の候補の場所。implementation が返したファイルと対象型の位置。
type ClosedTargetSite = (std::path::PathBuf, SourcePosition);

/// compare / scan の間だけ共有する、Rust の型名・定数の宣言側の答え。
///
/// 宣言側のソース・impl 候補の構文解析・再帰を含まない終端・trait ごとの implementation の
/// 応答を持つ。宣言側のソースは型名解決と配列長の評価器（`array_length`）が引く。
/// **どれもチャンクではなく、宣言のファイル・位置か trait で決まる**ので、
/// チャンクごとに作り直すと同じファイルを読み直し、同じ trait に尋ね直す
/// （`rules/architecture.md`「ファイル単位で決まる答えをチャンク単位で問い合わせない」）。
///
/// **1 つのセッションより長く持たない。** implementation の答えはサーバに見せた
/// ワークスペースで決まる。持ち主は `pipeline` の、セッション 1 つに 1 回の問い合わせの手順。
#[derive(Debug, Default)]
pub struct RustDeclarationCache {
    source_tree: SourceTree,
    sources: HashMap<std::path::PathBuf, Result<String, UnopenedReason>>,
    candidates: HashMap<std::path::PathBuf, Vec<RustImplCandidate>>,
    targets: HashMap<std::path::PathBuf, Vec<RustImplTarget>>,
    terminals: Vec<(DeclarationSite, RustTypeResolution)>,
    /// trait の宣言位置ごとの implementation の応答。`Answered` だけを持つ。
    implementations: Vec<(DeclarationSite, ImplementationOutcome)>,
    /// 入れ子の投影の 2 段目の候補ごとの、対象型の綴り（[`RustImplCandidate::closed_target`]）。
    /// 綴りにできなければ `None`。**型名を辿れた答えだけを持つ。** 辿れなかった理由には
    /// 読み込み前の答え（`ServerStillWorking` など）が混じり、後のチャンクなら辿れうる。
    closed_targets: Vec<(ClosedTargetSite, Option<String>)>,
    /// 短縮形の投影が指す supertrait。キーは実装している trait と関連型の宣言の位置。
    /// **選べた答えだけを持つ。** 辿れなかった理由には読み込み前の答えが混じる。
    supertrait_owners: Vec<((DeclarationSite, DeclarationSite), SupertraitOwner)>,
}

/// 短縮形の投影が指す supertrait（所有 trait）と、それを supertrait として書いた位置。
#[derive(Debug, Clone)]
struct SupertraitOwner {
    /// 所有 trait の宣言位置。
    site: DeclarationSite,
    /// 所有 trait の名前を supertrait として書いた trait 宣言のファイルと位置。
    /// implementation をここへ尋ねる。
    written_in: (std::path::PathBuf, SourcePosition),
}

impl RustDeclarationCache {
    pub(crate) fn new(source_tree: SourceTree) -> Self {
        Self {
            source_tree,
            ..Self::default()
        }
    }

    /// 宣言側のソース。読めなかった理由もファイルごとに 1 回だけ覚える。
    fn source_of(&mut self, path: &std::path::Path) -> Result<String, UnopenedReason> {
        self.sources
            .entry(path.to_owned())
            .or_insert_with(|| {
                self.source_tree
                    .semantic_source_of(path)
                    .map_err(|_| UnopenedReason::UnreadableDeclaringDocument)
            })
            .clone()
    }
}

/// 1 チャンクの型名を宣言側まで辿る手順。
///
/// **展開中の連鎖（`active` / `active_projections`）だけは共有しない。** 循環と展開の上限はその連鎖の中でだけ
/// 意味を持ち、そこから出る答え（`CyclicAlias` / `AliasExpansionLimit`）はキャッシュに入れない。
struct RustTypeResolver<'session> {
    session: &'session mut Session,
    cache: &'session mut RustDeclarationCache,
    active: Vec<DeclarationSite>,
    /// 辿っている途中の投影。書かれたファイルと、尋ねる位置（末尾の名前）。
    active_projections: Vec<(std::path::PathBuf, SourcePosition)>,
}

impl<'session> RustTypeResolver<'session> {
    fn new(session: &'session mut Session, cache: &'session mut RustDeclarationCache) -> Self {
        Self {
            session,
            cache,
            active: Vec::new(),
            active_projections: Vec::new(),
        }
    }

    /// 展開の途中にあるエイリアスの宣言と投影の数。
    fn depth(&self) -> usize {
        self.active.len() + self.active_projections.len()
    }

    /// ソースの位置から辿る。本物のプリミティブは宣言元を持たないので hover で確定する。
    ///
    /// # Errors
    ///
    /// hover / definition の往復が失敗したとき。
    fn reference_of(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        if reference
            .name()
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .any(|name| name == "Self")
        {
            // Why: 関連型 RHS の中の投影は、RHS を書いた位置から再帰して辿る。rustc は循環を
            // E0275 で拒否するが、木の上では書けるので、エイリアスの連鎖と同じ理由で止める。
            let key = (document.path().to_owned(), reference.position());
            if self.active_projections.contains(&key) {
                return Ok(Err(UnopenedReason::CyclicAlias));
            }
            if self.depth() >= MAXIMUM_ALIAS_DEPTH {
                return Ok(Err(UnopenedReason::AliasExpansionLimit));
            }
            self.active_projections.push(key);
            let result = self.projection_of(document, reference);
            self.active_projections.pop();
            return result;
        }
        let hover = match declared_spelling_of(self.session.hover(document, reference.position())?)
        {
            Ok(hover) => hover,
            Err(reason) => return Ok(Err(reason)),
        };
        if let Some(primitive) = primitive_spelling_of(hover.as_str()) {
            return Ok(Ok(RustTypeResolution::Opened(primitive)));
        }
        match DeclarationQuery::Definition.site_of(self.session, document, reference.position())? {
            Ok(site) => self.at_declaration(&site),
            Err(reason) => Ok(Err(reason)),
        }
    }

    /// trait 宣言の同一性を確認してから、関連型 RHS を開く。
    ///
    /// 直接囲む trait impl の定義を先に試し、使えない形なら完全修飾形の trait の impl を選ぶ
    /// （[`RustTypeResolver::selected_projection_of`]）。対象が Self を含む投影なら
    /// 入れ子の投影として 2 段目の impl を選ぶ（[`RustTypeResolver::nested_projection_of`]）。
    /// 直接囲む impl に定義の無い短縮形は、supertrait の impl を選ぶ
    /// （[`RustTypeResolver::supertrait_projection_of`]）。
    ///
    /// # Errors
    ///
    /// definition / hover の往復が失敗したとき。
    fn projection_of(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        let Some(projection) =
            RustProjectionSource::from_source(document.source(), reference.position())
        else {
            if let Some(qualified) =
                RustQualifiedProjection::from_source(document.source(), reference.position())
            {
                return self.selected_projection_of(document, reference, &qualified);
            }
            if let Some(nested) =
                RustNestedProjection::from_source(document.source(), reference.position())
            {
                return self.nested_projection_of(document, reference, &nested);
            }
            return match RustQualifiedProjection::from_shorthand(
                document.source(),
                reference.position(),
            ) {
                Some(shorthand) => self.supertrait_projection_of(document, reference, &shorthand),
                None => Ok(Err(UnopenedReason::UnresolvedAssociatedType)),
            };
        };
        if let Err(reason) = self.owning_trait_of(
            document,
            reference.position(),
            projection.implemented_trait().position(),
        )? {
            return Ok(Err(reason));
        }
        let resolved = match self.resolutions_of(document, projection.references())? {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };
        Ok(projection
            .resolution_with(&|name| resolved.get(name).cloned())
            .ok_or(UnopenedReason::UnopenableAssociatedType))
    }

    /// 関連型の名前（`member`）の宣言が `trait_position` に書かれた trait のメンバーなら、
    /// その trait の宣言位置。
    ///
    /// 同名の別 trait や supertrait の同名メンバーを、書かれた trait の関連型として扱わない
    /// （`UnresolvedAssociatedType`）。
    ///
    /// # Errors
    ///
    /// definition の往復が失敗したとき。
    fn owning_trait_of(
        &mut self,
        document: &SourceDocument,
        member: SourcePosition,
        trait_position: SourcePosition,
    ) -> Result<Result<DeclarationSite, UnopenedReason>, ClientError> {
        let query = DeclarationQuery::Definition;
        let member = match query.site_of(self.session, document, member)? {
            Ok(site) => site,
            Err(reason) => return Ok(Err(reason)),
        };
        let source = match self.cache.source_of(member.path()) {
            Ok(source) => source,
            Err(reason) => return Ok(Err(reason)),
        };
        let Some(owner) = associated_owner_position_of(&source, member.position()) else {
            return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
        };
        let implemented = match query.site_of(self.session, document, trait_position)? {
            Ok(site) => site,
            Err(reason) => return Ok(Err(reason)),
        };
        let same_trait = implemented.path() == member.path() && implemented.position() == owner;
        Ok(match same_trait {
            true => Ok(implemented),
            false => Err(UnopenedReason::UnresolvedAssociatedType),
        })
    }

    /// 完全修飾形の trait の impl から、型変数に使用側の型を当てはめるだけで一致する 1 つを
    /// 選んで RHS を開く。
    ///
    /// 対応する位置の型名は、候補側はそのソースの位置から、使用側は使用位置から辿り、
    /// **具体的な宣言元か、確かめたプリミティブ・開いた右辺が等しい**ときだけ一致とする。
    /// 綴りでは比べない（辿れなかった `Holder` 同士を一致にしない）。
    /// 候補の型変数に当たった使用側の具体的な型も、その型名を使用位置から辿って代入する。
    ///
    /// 一致した候補から 1 つを選ぶ規則と、選べなかったときの理由は
    /// [`UnselectedImpls::chosen_from`] が決める。選んだ impl に
    /// 関連型定義が無い（`default type`・属性付き・複数を含む）ときは `UnresolvedAssociatedType`。
    /// 代入する具体的な型の型名を辿れなければその理由、テンプレートにできなければ
    /// `UnopenableAssociatedType`。
    ///
    /// # Errors
    ///
    /// definition / implementation / hover / didOpen の往復が失敗したとき。
    fn selected_projection_of(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
        projection: &RustQualifiedProjection,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        let owner = match self.owning_trait_of(
            document,
            reference.position(),
            projection.trait_position(),
        )? {
            Ok(owner) => owner,
            Err(reason) => return Ok(Err(reason)),
        };
        self.selected_impl_projection_of(
            document,
            projection,
            &owner,
            document,
            projection.trait_position(),
        )
    }

    /// `owner` の trait の impl から、型変数に使用側の型を当てはめるだけで一致する 1 つを
    /// 選んで RHS を開く（[`RustTypeResolver::selected_projection_of`] の選択の部分）。
    ///
    /// implementation は `trait_document` の `trait_position`（`owner` の trait 名を書いた位置）
    /// へ尋ねる。完全修飾形では使用側の位置、短縮形では supertrait を書いた trait 宣言の位置。
    ///
    /// # Errors
    ///
    /// implementation / hover / definition / didOpen の往復が失敗したとき。
    fn selected_impl_projection_of(
        &mut self,
        document: &SourceDocument,
        projection: &RustQualifiedProjection,
        owner: &DeclarationSite,
        trait_document: &SourceDocument,
        trait_position: SourcePosition,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        let (sites, has_unreadable) =
            match self.implementation_of(trait_document, trait_position, owner)? {
                ImplementationOutcome::Answered {
                    sites,
                    has_unreadable,
                } => (sites, has_unreadable),
                ImplementationOutcome::NoAnswer => {
                    return Ok(Err(UnopenedReason::NoImplementationSite));
                }
                ImplementationOutcome::NotSupported => {
                    return Ok(Err(UnopenedReason::ImplementationNotProvided));
                }
                ImplementationOutcome::ServerStillWorking => {
                    return Ok(Err(UnopenedReason::ServerStillWorking));
                }
            };
        let mut unselected = UnselectedImpls {
            has_unreadable_site: has_unreadable,
            ..UnselectedImpls::default()
        };
        let mut used_names = Vec::new();
        let mut selected = Vec::new();
        for site in &sites {
            let source = match site.path() == document.path() {
                true => Ok(document.source().to_owned()),
                false => self.cache.source_of(site.path()),
            };
            let source = match source {
                Ok(source) => source,
                Err(_) => {
                    unselected.has_unreadable_file = true;
                    continue;
                }
            };
            let candidate = self
                .cache
                .candidates
                .entry(site.path().to_owned())
                .or_insert_with(|| RustImplCandidate::candidates_of(&source))
                .iter()
                .find(|candidate| candidate.target_position() == site.position())
                .cloned();
            if candidate.is_none() {
                // Why: 対象型の名前が違う impl は Self に当てはまらないので、照合し終えた側に数える。
                // 位置に impl が無い（マクロ生成など）なら何に当てはまるか分からない。
                let may_apply = self
                    .cache
                    .targets
                    .entry(site.path().to_owned())
                    .or_insert_with(|| RustImplTarget::targets_of(&source))
                    .iter()
                    .find(|target| target.position() == site.position())
                    .is_none_or(|target| target.may_apply_to(projection));
                unselected.has_skipped_impl |= may_apply;
            }
            let candidate = candidate.filter(|candidate| candidate.may_match(projection));
            let Some((binding, candidate)) = candidate
                .and_then(|candidate| Some((candidate.binding_with(projection)?, candidate)))
            else {
                continue;
            };
            let Ok(candidate_document) = SourceDocument::new(site.path(), source.clone()) else {
                unselected.has_unreadable_file = true;
                continue;
            };
            self.session.open_document(&candidate_document)?;
            match self.names_agree(document, &candidate_document, &binding, &mut used_names)? {
                NamesAgree::Yes => selected.push((binding, (candidate, candidate_document))),
                NamesAgree::No => {}
                NamesAgree::Untraced(reason) => {
                    unselected.untraced.get_or_insert(reason);
                }
                NamesAgree::UseSiteUntraced(reason) => return Ok(Err(reason)),
            }
        }
        let (binding, (candidate, candidate_document)) = match unselected.chosen_from(selected) {
            Ok(chosen) => chosen,
            Err(reason) => return Ok(Err(reason)),
        };
        let Some(definition) = RustAssociatedDefinition::from_impl_at(
            candidate_document.source(),
            candidate.target_position(),
            projection.associated_name(),
        ) else {
            return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
        };
        let mut captured = HashMap::new();
        for reference in binding.capture_references() {
            let cached = used_names
                .iter()
                .find(|(position, _)| *position == reference.position())
                .map(|(_, resolution)| resolution.clone());
            let resolution = match cached {
                Some(resolution) => resolution,
                None => self.reference_of(document, reference)?,
            };
            match resolution {
                Ok(resolution) => {
                    captured.insert(reference.name().to_owned(), resolution);
                }
                Err(reason) => return Ok(Err(reason)),
            }
        }
        let Some(definition) = binding
            .captures_with(&|name| captured.get(name).cloned())
            .and_then(|captures| definition.with_captures(captures))
        else {
            return Ok(Err(UnopenedReason::UnopenableAssociatedType));
        };
        let resolved = match self.resolutions_of(&candidate_document, definition.references())? {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };
        Ok(definition
            .resolution_with(&|name| resolved.get(name).cloned())
            .ok_or(UnopenedReason::UnopenableAssociatedType))
    }

    /// trait impl の中の短縮形 `Self::Name` の `Name` が、直接囲む impl の trait の
    /// supertrait の関連型なら、その supertrait の impl を選んで RHS を開く。
    ///
    /// 直接囲む impl の trait から supertrait の閉包を definition で辿り
    /// （[`RustTypeResolver::supertrait_owner_of`]）、**`Name` の関連型を宣言する trait が
    /// 閉包の中で `Name` の definition の所有 trait だけ**のときに、完全修飾形と同じ規則で
    /// impl を選ぶ（[`RustTypeResolver::selected_impl_projection_of`]）。
    /// 閉包の答えは実装している trait と関連型の宣言の組ごとに覚え、チャンクをまたいで使い回す。
    ///
    /// **definition が返した所有 trait だけでは決めない。** rust-analyzer は同名の関連型を持つ
    /// supertrait が 2 つある形（rustc は E0221）でも片方を返す。
    /// **読めない trait 宣言（std の `const trait` など）は閉包から外して辿り続ける。**
    /// 外して困るのは同名の関連型を読み落とすことだけで、それは rustc が拒否する形に限られる。
    ///
    /// 所有 trait 以外にも宣言する trait がある、所有 trait が supertrait として現れない、所有 trait を
    /// 型引数付きで書いた supertrait があるときは `UnresolvedAssociatedType`。所有 trait に
    /// 届かず、辿れなかった supertrait があればその最初の理由。
    ///
    /// # Errors
    ///
    /// definition / implementation / hover / didOpen の往復が失敗したとき。
    fn supertrait_projection_of(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
        projection: &RustQualifiedProjection,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        let query = DeclarationQuery::Definition;
        let member = match query.site_of(self.session, document, reference.position())? {
            Ok(site) => site,
            Err(reason) => return Ok(Err(reason)),
        };
        let member_source = match self.cache.source_of(member.path()) {
            Ok(source) => source,
            Err(reason) => return Ok(Err(reason)),
        };
        let Some(owner_position) = associated_owner_position_of(&member_source, member.position())
        else {
            return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
        };
        let implemented =
            match query.site_of(self.session, document, projection.trait_position())? {
                Ok(site) => site,
                Err(reason) => return Ok(Err(reason)),
            };
        let key = (implemented.clone(), member.clone());
        let cached = self
            .cache
            .supertrait_owners
            .iter()
            .find(|(cached, _)| *cached == key)
            .map(|(_, owner)| owner.clone());
        let owner = match cached {
            Some(owner) => owner,
            None => {
                let owner = match self.supertrait_owner_of(
                    implemented,
                    &member,
                    owner_position,
                    projection.associated_name(),
                )? {
                    Ok(owner) => owner,
                    Err(reason) => return Ok(Err(reason)),
                };
                self.cache.supertrait_owners.push((key, owner.clone()));
                owner
            }
        };
        let source = match self.cache.source_of(&owner.written_in.0) {
            Ok(source) => source,
            Err(reason) => return Ok(Err(reason)),
        };
        let Ok(trait_document) = SourceDocument::new(&owner.written_in.0, source) else {
            return Ok(Err(UnopenedReason::UnreadableDeclaringDocument));
        };
        self.session.open_document(&trait_document)?;
        self.selected_impl_projection_of(
            document,
            projection,
            &owner.site,
            &trait_document,
            owner.written_in.1,
        )
    }

    /// `implemented` の trait から supertrait の閉包を辿り、所有 trait（宣言位置は `member` の
    /// ファイルの `owner_position`）を supertrait として書いた位置を返す。
    ///
    /// **所有 trait は `name` を宣言している側に、宣言を読めなくても数える。** definition が
    /// 関連型の宣言に届いた時点で確かめてある。読めた他の trait が `name` を宣言していれば曖昧。
    ///
    /// # Errors
    ///
    /// definition / didOpen の往復が失敗したとき。
    fn supertrait_owner_of(
        &mut self,
        implemented: DeclarationSite,
        member: &DeclarationSite,
        owner_position: SourcePosition,
        name: &str,
    ) -> Result<Result<SupertraitOwner, UnopenedReason>, ClientError> {
        let query = DeclarationQuery::Definition;
        let mut visited = vec![implemented.clone()];
        let mut pending = vec![implemented];
        let mut declaring = Vec::new();
        let mut untraced = None;
        let mut owner = None;
        while let Some(site) = pending.pop() {
            let source = match self.cache.source_of(site.path()) {
                Ok(source) => source,
                Err(reason) => {
                    untraced.get_or_insert(reason);
                    continue;
                }
            };
            let Some(declaration) = RustTraitDeclaration::from_source(&source, site.position())
            else {
                continue;
            };
            if declaration.declares(name) {
                declaring.push(site.clone());
            }
            if declaration.supertraits().is_empty() {
                continue;
            }
            let Ok(trait_document) = SourceDocument::new(site.path(), source) else {
                untraced.get_or_insert(UnopenedReason::UnreadableDeclaringDocument);
                continue;
            };
            self.session.open_document(&trait_document)?;
            for supertrait in declaration.supertraits() {
                let named =
                    match query.site_of(self.session, &trait_document, supertrait.position())? {
                        Ok(named) => named,
                        Err(reason) => {
                            untraced.get_or_insert(reason);
                            continue;
                        }
                    };
                let names_owner =
                    named.path() == member.path() && named.position() == owner_position;
                if names_owner && supertrait.has_arguments() {
                    return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
                }
                if names_owner && owner.is_none() {
                    owner = Some(SupertraitOwner {
                        site: named.clone(),
                        written_in: (site.path().to_owned(), supertrait.position()),
                    });
                }
                if !visited.contains(&named) {
                    visited.push(named.clone());
                    pending.push(named);
                }
            }
        }
        let Some(owner) = owner else {
            return Ok(Err(
                untraced.unwrap_or(UnopenedReason::UnresolvedAssociatedType)
            ));
        };
        if declaring.iter().any(|declared| *declared != owner.site) {
            return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
        }
        Ok(Ok(owner))
    }

    /// 入れ子の投影 `<X as Trait>::Name` の、2 段目の impl の RHS を開く。
    ///
    /// `X` を使用側の位置から辿り、**型変数にも Self にも依存しない綴り**に閉じたときだけ、
    /// 型パラメータを持たない impl のうち対象型の綴りが等しいものを選ぶ
    /// （[`RustImplCandidate::closed_target`]）。等しい impl は coherence により 1 つしか
    /// 無いので、見つかった時点で決めてよく、読めない候補が残っていても選び直さない。
    /// 2 段目の RHS の Self には `X` を当てる。
    ///
    /// `X` を辿れなければその理由。`X` が閉じない（使用側の型変数・Self に依存する）・
    /// 選んだ impl に関連型定義が無いときは `UnresolvedAssociatedType`。等しい impl が
    /// 無ければ、別の impl の選択と同じ 0 件の理由（[`UnselectedImpls::reason_with`]）。
    /// RHS を開けなければ `UnopenableAssociatedType`。
    ///
    /// # Errors
    ///
    /// definition / implementation / hover / didOpen の往復が失敗したとき。
    fn nested_projection_of(
        &mut self,
        document: &SourceDocument,
        reference: &TypeReference,
        projection: &RustNestedProjection,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        let owner = match self.owning_trait_of(
            document,
            reference.position(),
            projection.trait_position(),
        )? {
            Ok(owner) => owner,
            Err(reason) => return Ok(Err(reason)),
        };
        let inner = match self.reference_of(document, projection.inner())? {
            Ok(inner) => inner,
            Err(reason) => return Ok(Err(reason)),
        };
        let Some(target) = inner.closed_spelling().map(str::to_owned) else {
            return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
        };
        let (sites, has_unreadable) =
            match self.implementation_of(document, projection.trait_position(), &owner)? {
                ImplementationOutcome::Answered {
                    sites,
                    has_unreadable,
                } => (sites, has_unreadable),
                ImplementationOutcome::NoAnswer => {
                    return Ok(Err(UnopenedReason::NoImplementationSite));
                }
                ImplementationOutcome::NotSupported => {
                    return Ok(Err(UnopenedReason::ImplementationNotProvided));
                }
                ImplementationOutcome::ServerStillWorking => {
                    return Ok(Err(UnopenedReason::ServerStillWorking));
                }
            };
        let mut unselected = UnselectedImpls {
            has_unreadable_site: has_unreadable,
            ..UnselectedImpls::default()
        };
        let mut chosen = None;
        for site in &sites {
            let source = match site.path() == document.path() {
                true => Ok(document.source().to_owned()),
                false => self.cache.source_of(site.path()),
            };
            let Ok(source) = source else {
                unselected.has_unreadable_file = true;
                continue;
            };
            let closed = self
                .cache
                .candidates
                .entry(site.path().to_owned())
                .or_insert_with(|| RustImplCandidate::candidates_of(&source))
                .iter()
                .find(|candidate| candidate.target_position() == site.position())
                .and_then(RustImplCandidate::closed_target);
            let Some(closed) = closed else {
                continue;
            };
            let Ok(candidate_document) = SourceDocument::new(site.path(), source) else {
                unselected.has_unreadable_file = true;
                continue;
            };
            let key = (site.path().to_owned(), site.position());
            let cached = self
                .cache
                .closed_targets
                .iter()
                .find(|(cached, _)| *cached == key)
                .map(|(_, spelled)| spelled.clone());
            let spelled = match cached {
                Some(spelled) => Ok(spelled),
                None => {
                    self.session.open_document(&candidate_document)?;
                    let spelled = self
                        .resolutions_of(&candidate_document, closed.references())?
                        .map(|resolved| closed.spelling_with(&|name| resolved.get(name).cloned()));
                    if let Ok(spelled) = &spelled {
                        self.cache.closed_targets.push((key, spelled.clone()));
                    }
                    spelled
                }
            };
            match spelled {
                Ok(spelled) if spelled.as_deref() == Some(target.as_str()) => {
                    chosen = Some((site.position(), candidate_document));
                    break;
                }
                Ok(_) => {}
                Err(reason) => {
                    unselected.untraced.get_or_insert(reason);
                }
            }
        }
        let Some((target_position, candidate_document)) = chosen else {
            return Ok(Err(unselected.reason_with(0)));
        };
        self.session.open_document(&candidate_document)?;
        let Some(definition) = RustAssociatedDefinition::from_impl_at(
            candidate_document.source(),
            target_position,
            projection.associated_name(),
        ) else {
            return Ok(Err(UnopenedReason::UnresolvedAssociatedType));
        };
        let resolved = match self.resolutions_of(&candidate_document, definition.references())? {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };
        Ok(definition
            .resolution_with(&|name| resolved.get(name).cloned())
            .and_then(|resolution| resolution.with_self_bound(&target))
            .ok_or(UnopenedReason::UnopenableAssociatedType))
    }

    /// `trait_position` に書かれた trait（宣言位置は `owner`）の impl の場所。
    ///
    /// **キーは問い合わせた位置ではなく trait の宣言位置。** 答えは trait で決まるので、
    /// 別のチャンク・別のファイルから同じ trait を尋ねても尋ね直さない。
    /// **`Answered` だけを覚える。** 空（[`ImplementationOutcome::NoAnswer`]）や落ち着かなかった
    /// 答え（[`ImplementationOutcome::ServerStillWorking`]）を使い回すと、後のチャンクが
    /// 尋ね直せば取れた答えを落とす。
    /// 届いた答えを落ち着いたものとして扱えるのは、implementation 自身が作業に触れていない
    /// 答えだけを返すから（`lsp::Connection::implementation`）。**作業の通知を出さずに件数の
    /// 欠けた答えを返すサーバは捉えられない** — その答えを後のチャンクにも使う緩みが残る。
    ///
    /// # Errors
    ///
    /// implementation の往復が失敗したとき。
    fn implementation_of(
        &mut self,
        document: &SourceDocument,
        trait_position: SourcePosition,
        owner: &DeclarationSite,
    ) -> Result<ImplementationOutcome, ClientError> {
        let cached = self
            .cache
            .implementations
            .iter()
            .find(|(site, _)| site == owner)
            .map(|(_, outcome)| outcome.clone());
        if let Some(outcome) = cached {
            return Ok(outcome);
        }
        let outcome = self.session.implementation(document, trait_position)?;
        if let ImplementationOutcome::Answered { .. } = outcome {
            self.cache
                .implementations
                .push((owner.clone(), outcome.clone()));
        }
        Ok(outcome)
    }

    /// 束縛が対応付けた型名の組が、すべて同じ型を指すか。
    ///
    /// **比べてよいのは具体的な宣言元（`Declared`）と、確かめたプリミティブ・開いた右辺
    /// （`Opened`）だけ。** ジェネリックなエイリアスなどに当たった組は、当てはめる前の
    /// テンプレートどうしになるので一致にしない（偽陰性側）。
    ///
    /// # Errors
    ///
    /// hover / definition の往復が失敗したとき。
    fn names_agree(
        &mut self,
        document: &SourceDocument,
        candidate_document: &SourceDocument,
        binding: &RustImplBinding,
        used_names: &mut Vec<(SourcePosition, Result<RustTypeResolution, UnopenedReason>)>,
    ) -> Result<NamesAgree, ClientError> {
        for (candidate, used) in binding.names() {
            let cached = used_names
                .iter()
                .find(|(position, _)| *position == used.position())
                .map(|(_, resolution)| resolution.clone());
            let used_resolution = match cached {
                Some(resolution) => resolution,
                None => {
                    let resolution = self.reference_of(document, used)?;
                    used_names.push((used.position(), resolution.clone()));
                    resolution
                }
            };
            let used_resolution = match used_resolution {
                Ok(resolution) => resolution,
                Err(reason) => return Ok(NamesAgree::UseSiteUntraced(reason)),
            };
            let candidate_resolution = match self.reference_of(candidate_document, candidate)? {
                Ok(resolution) => resolution,
                Err(reason) => return Ok(NamesAgree::Untraced(reason)),
            };
            let comparable = matches!(
                used_resolution,
                RustTypeResolution::Declared(_) | RustTypeResolution::Opened(_)
            );
            if !comparable || candidate_resolution != used_resolution {
                return Ok(NamesAgree::No);
            }
        }
        Ok(NamesAgree::Yes)
    }

    /// `references` をそれぞれ `document` の位置から辿り、綴りから解決を引く表にする。
    /// 1 つでも辿れなければ、最初の理由。
    ///
    /// # Errors
    ///
    /// hover / definition の往復が失敗したとき。
    fn resolutions_of(
        &mut self,
        document: &SourceDocument,
        references: &[TypeReference],
    ) -> Result<Result<HashMap<String, RustTypeResolution>, UnopenedReason>, ClientError> {
        let mut resolved = HashMap::new();
        for reference in references {
            match self.reference_of(document, reference)? {
                Ok(resolution) => {
                    resolved.insert(reference.name().to_owned(), resolution);
                }
                Err(reason) => return Ok(Err(reason)),
            }
        }
        Ok(Ok(resolved))
    }

    /// 宣言元をキーに循環を検出する。展開済みの連鎖をキャッシュしないので上限は順序に依存しない。
    ///
    /// # Errors
    ///
    /// 宣言 hover / definition / didOpen の往復が失敗したとき。
    fn at_declaration(
        &mut self,
        site: &DeclarationSite,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        if self.active.contains(site) {
            return Ok(Err(UnopenedReason::CyclicAlias));
        }
        if let Some((_, terminal)) = self
            .cache
            .terminals
            .iter()
            .find(|(cached, _)| cached == site)
        {
            let alias_at_limit = matches!(terminal, RustTypeResolution::Generic(_))
                && self.depth() >= MAXIMUM_ALIAS_DEPTH;
            if alias_at_limit {
                return Ok(Err(UnopenedReason::AliasExpansionLimit));
            }
            return Ok(Ok(terminal.clone()));
        }
        let hover = match declared_spelling_of(self.session.hover_at_declaration(site)?) {
            Ok(hover) => hover,
            Err(reason) => return Ok(Err(reason)),
        };
        let alias = RustTypeResolution::from_spelling(hover.as_str());
        if alias == RustTypeResolution::NotAnAlias {
            let identity = format!(
                "@type({:?}, {}, {})",
                site.path(),
                site.position().line(),
                site.position().character()
            );
            let terminal = RustTypeResolution::Declared(identity);
            self.cache.terminals.push((site.clone(), terminal.clone()));
            return Ok(Ok(terminal));
        }
        if self.depth() >= MAXIMUM_ALIAS_DEPTH {
            return Ok(Err(UnopenedReason::AliasExpansionLimit));
        }
        let source = match self.cache.source_of(site.path()) {
            Ok(source) => source,
            Err(reason) => return Ok(Err(reason)),
        };
        if let RustTypeResolution::Generic(_) = alias {
            let declaration = TypeDeclaration::new(String::new(), site.clone());
            if let Some(reason) =
                rust_alias_unopened_reason(self.session, &declaration, &source, &alias)?
            {
                return Ok(Err(reason));
            }
            self.cache.terminals.push((site.clone(), alias.clone()));
            return Ok(Ok(alias));
        }
        let Some(body) = RustAliasSource::from_source(&source, site.position()) else {
            return Ok(Err(UnopenedReason::UnopenableAlias));
        };
        let Ok(document) = SourceDocument::new(site.path(), source) else {
            return Ok(Err(UnopenedReason::UnreadableDeclaringDocument));
        };
        self.session.open_document(&document)?;
        self.active.push(site.clone());
        let result = self.body_of(&document, &body);
        self.active.pop();
        result
    }

    /// 右辺の名前を宣言側で解決し、解決済みの綴りだけを構文側へ渡す。
    ///
    /// # Errors
    ///
    /// 名前の問い合わせの往復が失敗したとき。
    fn body_of(
        &mut self,
        document: &SourceDocument,
        body: &RustAliasSource,
    ) -> Result<Result<RustTypeResolution, UnopenedReason>, ClientError> {
        let resolved = match self.resolutions_of(document, body.references())? {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };
        let spelling = match evaluated_array_spelling_of(
            self.session,
            self.cache,
            document,
            body.array_lengths(),
        )? {
            Ok(spelling) => spelling,
            Err(reason) => return Ok(Err(reason)),
        };
        let alias =
            RustTypeResolution::from_spelling_with(&spelling, &|name| resolved.get(name).cloned());
        match alias {
            RustTypeResolution::Opened(_) => Ok(Ok(alias)),
            RustTypeResolution::ExpansionLimit => Ok(Err(UnopenedReason::AliasExpansionLimit)),
            RustTypeResolution::Declared(_)
            | RustTypeResolution::Generic(_)
            | RustTypeResolution::Associated { .. }
            | RustTypeResolution::NotAnAlias
            | RustTypeResolution::Unresolved
            | RustTypeResolution::Unopenable => Ok(Err(UnopenedReason::UnopenableAlias)),
        }
    }
}

/// impl を 1 つに選べなかったときに、その理由を決める材料。
#[derive(Debug, Default)]
struct UnselectedImpls {
    /// 候補側の型名を辿れなかった最初の理由。
    untraced: Option<UnopenedReason>,
    /// 候補のファイルを読めなかった、またはドキュメントにできなかったか。
    has_unreadable_file: bool,
    /// implementation が返した場所に、パスとして読めない URI があったか。
    has_unreadable_site: bool,
    /// implementation が返した場所に、候補として読めない impl（境界・属性・マクロ生成など）が
    /// あったか。
    has_skipped_impl: bool,
}

impl UnselectedImpls {
    /// 一致した候補から 1 つを選ぶ。選べなければその理由。
    ///
    /// **型変数だけを当てはめた候補が 1 つあれば、それを選ぶ。** 使用側の型変数は Sized なので
    /// 確実に当てはまり、coherence により他の候補は当てはまらない（unsized な型の固有 impl と
    /// 境界の無い blanket impl がどちらも一致する形）。
    /// **具体的な型を当てはめた候補だけなら、それがちょうど 1 つで、implementation が返した
    /// impl をすべて照合し終えたときだけ選ぶ。** 境界の無い impl にも暗黙の `Sized` があり、
    /// unsized な型には読めなかった別の impl が共存できる。照合し終えていなければ
    /// [`Self::reason_with`] の 0 件の理由（候補として読めない impl だけなら
    /// `UnresolvedAssociatedType`）。
    fn chosen_from<T>(
        self,
        selected: Vec<(RustImplBinding, T)>,
    ) -> Result<(RustImplBinding, T), UnopenedReason> {
        let (variables_only, concrete): (Vec<_>, Vec<_>) = selected
            .into_iter()
            .partition(|(binding, _)| !binding.binds_concrete_types());
        let matched = variables_only.len() + concrete.len();
        if let Ok([chosen]) = <[_; 1]>::try_from(variables_only) {
            return Ok(chosen);
        }
        if matched != concrete.len() {
            return Err(self.reason_with(matched));
        }
        match <[_; 1]>::try_from(concrete) {
            Ok([chosen]) if self.is_complete() => Ok(chosen),
            Ok(_) => Err(self.reason_with(0)),
            Err(_) => Err(self.reason_with(matched)),
        }
    }

    /// implementation が返した impl を、すべて読んで照合し終えたか。
    ///
    /// 対象型の末尾の名前が違う impl は照合し終えた側に数える（別名で書いた本物の impl を
    /// 取りこぼす緩みは残る）。
    fn is_complete(&self) -> bool {
        let incomplete = self.untraced.is_some()
            || self.has_unreadable_file
            || self.has_unreadable_site
            || self.has_skipped_impl;
        !incomplete
    }

    /// 一致した候補の数から理由を決める。
    ///
    /// **2 つ以上一致したら、材料に関わらず `UnresolvedAssociatedType`。** coherence が
    /// 成り立つなら起きない形で、辿れなかった候補を直しても 1 つに決まらない。
    /// **0 件なら、照合まで進めたが辿れなかった候補を先に出す。** 読めないファイルは
    /// 対象型の名前で絞る前に数えるので、無関係な impl のファイルも含みうる。
    fn reason_with(self, matched: usize) -> UnopenedReason {
        if matched > 0 {
            return UnopenedReason::UnresolvedAssociatedType;
        }
        if let Some(reason) = self.untraced {
            return reason;
        }
        if self.has_unreadable_file {
            return UnopenedReason::UnreadableDeclaringDocument;
        }
        if self.has_unreadable_site {
            return UnopenedReason::UnreadableImplementation;
        }
        UnopenedReason::UnresolvedAssociatedType
    }
}

/// 候補 impl の型名の組を、使用側と照合した結果。
enum NamesAgree {
    /// すべての組が同じ型を指した。
    Yes,
    /// 違う型を指す組があった。
    No,
    /// 候補側の型名を辿れなかった。他の候補が一致すれば選べるので、理由だけ覚える。
    Untraced(UnopenedReason),
    /// 使用側の型名を辿れなかった。どの候補とも照合できないので、その理由で止まる。
    UseSiteUntraced(UnopenedReason),
}

/// 右辺のプリミティブ表記が、その宣言側で同じプリミティブを指すか確認する。
/// 型や import で shadow されていたら、展開できない理由を返す。
///
/// # Errors
///
/// ドキュメントの通知・hover の往復が失敗したとき。
fn rust_alias_unopened_reason(
    session: &mut Session,
    declaration: &TypeDeclaration,
    source: &str,
    alias: &RustTypeResolution,
) -> Result<Option<UnopenedReason>, ClientError> {
    let Some(primitives) =
        primitive_references_of_alias(source, declaration.site().position(), alias)
    else {
        return Ok(Some(UnopenedReason::UnopenableAlias));
    };
    let Ok(document) = SourceDocument::new(declaration.site().path(), source.to_owned()) else {
        return Ok(Some(UnopenedReason::UnreadableDeclaringDocument));
    };
    session.open_document(&document)?;
    for primitive in primitives {
        let spelling = match declared_spelling_of(session.hover(&document, primitive.position())?) {
            Ok(spelling) => spelling,
            Err(reason) => return Ok(Some(reason)),
        };
        // typeDefinition は別のプリミティブへのエイリアスにも空を返すため、
        // 右辺の名前そのものへの hover で、元のプリミティブ表記と一致するか見る。
        if spelling.as_str() != primitive.name() {
            return Ok(Some(UnopenedReason::UnopenableAlias));
        }
    }
    Ok(None)
}

/// 宣言の場所を尋ねる問い合わせ。
///
/// **届かなかった理由の語彙を問い合わせと一緒に持つ。** 尋ねた問い合わせと
/// 別の名前で「提供していない」と出すと、利用者が確かめる相手を取り違える。
#[derive(Debug, Clone, Copy)]
enum DeclarationQuery {
    /// `textDocument/typeDefinition`。TypeScript で使う。
    TypeDefinition,
    /// `textDocument/definition`。Rust で使う。
    Definition,
}

impl DeclarationQuery {
    /// その位置の宣言の場所を尋ねる。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、往復が失敗したとき。
    fn ask(
        self,
        session: &mut Session,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<DeclarationSiteOutcome, ClientError> {
        match self {
            Self::TypeDefinition => session.type_definition(document, position),
            Self::Definition => session.definition(document, position),
        }
    }

    /// その位置の宣言の場所を尋ね、届かなければこの問い合わせの理由を返す。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、往復が失敗したとき。
    fn site_of(
        self,
        session: &mut Session,
        document: &SourceDocument,
        position: SourcePosition,
    ) -> Result<Result<DeclarationSite, UnopenedReason>, ClientError> {
        Ok(match self.ask(session, document, position)? {
            DeclarationSiteOutcome::Answered(site) => Ok(site),
            DeclarationSiteOutcome::NoAnswer => Err(self.no_answer()),
            DeclarationSiteOutcome::Unreadable { .. } => Err(self.unreadable()),
            DeclarationSiteOutcome::NotSupported => Err(self.not_provided()),
            DeclarationSiteOutcome::ServerStillWorking => Err(UnopenedReason::ServerStillWorking),
        })
    }

    /// サーバが宣言の場所を答えなかったときの理由。
    fn no_answer(self) -> UnopenedReason {
        match self {
            Self::TypeDefinition => UnopenedReason::NoDeclarationSite,
            Self::Definition => UnopenedReason::NoDefinitionSite,
        }
    }

    /// サーバがこの問い合わせを提供していなかったときの理由。
    fn not_provided(self) -> UnopenedReason {
        match self {
            Self::TypeDefinition => UnopenedReason::TypeDefinitionNotProvided,
            Self::Definition => UnopenedReason::DefinitionNotProvided,
        }
    }

    /// 返った場所をパスとして読めなかったときの理由。
    fn unreadable(self) -> UnopenedReason {
        match self {
            Self::TypeDefinition => UnopenedReason::UnreadableTypeDefinition,
            Self::Definition => UnopenedReason::UnreadableDefinition,
        }
    }

    /// 型名 1 つずつにこの問い合わせを尋ね、宣言の場所が取れたものと届かなかったものに分ける。
    ///
    /// # Errors
    ///
    /// そのドキュメントを開かせていないとき、往復が失敗したとき。
    fn traced_type_names_of(
        self,
        session: &mut Session,
        document: &SourceDocument,
        type_references: &[TypeReference],
    ) -> Result<TracedTypeNames, ClientError> {
        let mut declared = Vec::new();
        let mut unopened = Vec::new();

        for reference in type_references {
            let name = reference.name().to_owned();

            match self.ask(session, document, reference.position())? {
                DeclarationSiteOutcome::Answered(site) => {
                    declared.push(TypeDeclaration::new(name, site));
                }
                DeclarationSiteOutcome::NoAnswer => {
                    unopened.push(UnopenedTypeName::new(name, self.no_answer()));
                }
                DeclarationSiteOutcome::Unreadable { .. } => {
                    unopened.push(UnopenedTypeName::new(name, self.unreadable()));
                }
                DeclarationSiteOutcome::NotSupported => {
                    unopened.push(UnopenedTypeName::new(name, self.not_provided()));
                }
                DeclarationSiteOutcome::ServerStillWorking => {
                    unopened.push(UnopenedTypeName::new(
                        name,
                        UnopenedReason::ServerStillWorking,
                    ));
                }
            }
        }

        Ok(TracedTypeNames::new(declared, unopened))
    }
}

/// 宣言の位置へ hover を送り、型エイリアスの右辺を開く。
///
/// `traced` は [`traced_type_names_of`] が返した結果。**宣言のファイルは先に
/// 呼び出し側が開かせておく**（開かせていないファイルへの hover は綴りを持たない
/// 応答になる）。
///
/// **エイリアスでなかった型名は落とす。** `interface` / `class` に右辺が無いのは
/// **サーバの答え**で、開けなかったのとは別物（綴りのまま比べてよい）。
/// **右辺はあるのに差し込めなかった型名は落とさない**（`DeclaredAlias`）。
///
/// # Errors
///
/// 往復が失敗したとき。
pub fn opened_type_names_of(
    session: &mut Session,
    traced: TracedTypeNames,
) -> Result<TracedTypeNames, ClientError> {
    opened_type_names_with(session, traced, declared_type_of)
}

/// 言語ごとの宣言の読み方を使い、開けた綴りと開けなかった理由を残す。
///
/// # Errors
///
/// 宣言 hover の往復が失敗したとき。
fn opened_type_names_with(
    session: &mut Session,
    traced: TracedTypeNames,
    type_of: impl Fn(&str) -> DeclaredAlias,
) -> Result<TracedTypeNames, ClientError> {
    let mut resolutions = Vec::new();
    let mut unopened = Vec::new();

    for declaration in traced.declared() {
        let name = declaration.name().to_owned();

        let declared = match declared_spelling_of(session.hover_at_declaration(declaration.site())?)
        {
            Ok(declared) => declared,
            Err(reason) => {
                unopened.push(UnopenedTypeName::new(name, reason));
                continue;
            }
        };

        match type_of(declared.as_str()) {
            DeclaredAlias::Opened(resolved) => resolutions.push((name, resolved)),
            // 開く先が無いのはサーバの答え。綴りのまま比べてよい。
            DeclaredAlias::NotAnAlias => continue,
            DeclaredAlias::Unopenable => {
                unopened.push(UnopenedTypeName::new(name, UnopenedReason::UnopenableAlias))
            }
        }
    }

    Ok(traced
        .with_resolved(ResolvedTypes::new(resolutions))
        .with_unopened(unopened))
}

/// 宣言側の hover 応答を綴りか、開けなかった理由に分ける。
fn declared_spelling_of(outcome: HoverOutcome) -> Result<SignatureText, UnopenedReason> {
    match outcome {
        HoverOutcome::Answered(spelling) => Ok(spelling),
        HoverOutcome::NoAnswer => Err(UnopenedReason::NoSpellingAtDeclaration),
        HoverOutcome::Unreadable => Err(UnopenedReason::UnreadableDeclarationHover),
        HoverOutcome::ServerStillWorking => Err(UnopenedReason::ServerStillWorking),
        HoverOutcome::NotSupported => Err(UnopenedReason::HoverNotProvided),
    }
}

/// 宣言の綴りを読んだ結果。
///
/// **「エイリアスではない」と「エイリアスだが開けない」を分ける。** 前者は
/// **開く先が無いというサーバの答え**なので綴りのまま比べてよく、後者は
/// **サーバは右辺を返しているのに dryguard が差し込めていない**ので、
/// 綴りのまま比べた結果を答えにできない
/// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DeclaredAlias {
    /// 型エイリアスで、差し込める右辺があった。
    Opened(String),
    /// 型エイリアスではなかった（`interface` / `class` / `enum`）。
    NotAnAlias,
    /// 型エイリアスだが、右辺を差し込める形にできなかった。
    Unopenable,
}

/// hover が返した宣言の綴りから、その名前が指す型の綴りを読む。
///
/// `declared` は宣言の位置へ hover を送って返った綴り（`type Amount = number` /
/// `interface User` / `class Invoice`）。
///
/// **型引数を取るエイリアスは開かない。** `type Box<T> = { value: T }` の右辺を
/// `Box<string>` の位置へ差し込むと `{ value: T }<string>` になり、綴りとして壊れる。
/// 型引数の当てはめには型そのものの構文解析が要る。**開かないだけで、開く先はある**ので
/// [`DeclaredAlias::Unopenable`] を返す。
///
/// **1 段しか開かない。** `type A = B` の右辺は `B` のままになる。2 段目を開くには
/// `B` が書かれている位置が要り、それは宣言のあるファイルの中にあるので、
/// **もう一度そのファイルを構文木にするところから始まる**。
fn declared_type_of(declared: &str) -> DeclaredAlias {
    let Some(aliased) = declared.trim().strip_prefix(ALIAS_KEYWORD) else {
        return DeclaredAlias::NotAnAlias;
    };
    // ここから先は `type` の宣言。右辺を読み取れなくても、**開く先が無いのとは別**。
    let Some((name, resolved)) = aliased.split_once(ALIAS_MARKER) else {
        return DeclaredAlias::Unopenable;
    };

    if name.contains(TYPE_ARGUMENTS_START) {
        return DeclaredAlias::Unopenable;
    }

    let resolved = resolved.trim();
    if resolved.is_empty() {
        return DeclaredAlias::Unopenable;
    }

    DeclaredAlias::Opened(resolved.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_staged_semantics_reads_rust_and_swift_declarations_from_the_index() {
        let root = crate::test_support::repository_path("src");
        let sources = SourceTree::staged_fixture(
            &root,
            &[
                ("lib.rs", b"pub type Amount = u32;"),
                ("Shop.swift", b"typealias Price = Int"),
            ],
        );
        let mut rust = RustDeclarationCache::new(sources.clone());
        let mut swift = SwiftDeclarationCache::new(sources);
        assert_eq!(
            rust.source_of(&root.join("lib.rs")).unwrap(),
            "pub type Amount = u32;"
        );
        assert_eq!(
            swift.source_of(&root.join("Shop.swift")).unwrap(),
            "typealias Price = Int"
        );
    }

    fn answered(text: &str) -> HoverOutcome {
        let Some(text) = SignatureText::new(text.to_owned()) else {
            panic!("テストが渡す綴りは空でない: {text}");
        };
        HoverOutcome::Answered(text)
    }

    #[test]
    fn test_java_qualified_name_of_an_answered_hover_is_the_qualified_name() {
        let Ok(name) = java_qualified_name_of(&answered("java.util.List<Integer>"), "List") else {
            panic!("完全修飾名の綴りは読める");
        };
        assert_eq!(
            Some(name),
            JavaQualifiedTypeName::from_hover("java.util.List", "List")
        );
    }

    #[test]
    fn test_java_qualified_name_of_a_hover_without_a_qualified_name_has_no_definition_site() {
        // 型変数・パッケージの無い型は単純名で返る
        assert_eq!(
            java_qualified_name_of(&answered("T"), "T"),
            Err(UnopenedReason::NoJavaDefinitionSite)
        );
    }

    #[test]
    fn test_java_qualified_name_of_no_answer_has_no_definition_site() {
        // 解決できない型名には、jdtls は空の hover を返す
        assert_eq!(
            java_qualified_name_of(&HoverOutcome::NoAnswer, "Undefined"),
            Err(UnopenedReason::NoJavaDefinitionSite)
        );
    }

    #[test]
    fn test_java_qualified_name_of_a_working_server_is_server_still_working() {
        // 走らせ直せば測れることを、理由で出す
        assert_eq!(
            java_qualified_name_of(&HoverOutcome::ServerStillWorking, "List"),
            Err(UnopenedReason::ServerStillWorking)
        );
    }

    #[test]
    fn test_java_qualified_name_of_a_server_without_hover_is_hover_not_provided() {
        assert_eq!(
            java_qualified_name_of(&HoverOutcome::NotSupported, "List"),
            Err(UnopenedReason::HoverNotProvided)
        );
    }

    #[test]
    fn test_java_qualified_name_of_an_unreadable_hover_is_unreadable_type_name_hover() {
        assert_eq!(
            java_qualified_name_of(&HoverOutcome::Unreadable, "List"),
            Err(UnopenedReason::UnreadableTypeNameHover)
        );
    }

    /// 宣言の場所を 1 度だけ答え、2 度目からは `null` を返す、sourcekit-lsp のフェイク。
    ///
    /// **2 度目に答えないのは、尋ね直したことを結果に出すため。** 尋ね直した型名は
    /// 「宣言の場所が無い」に倒れるので、往復の回数を数えずに答えの状態で確かめられる
    /// （`rules/testing.md`「モックは使わない」）。
    #[cfg(unix)]
    const SWIFT_SERVER_ANSWERING_ONCE: &str = r#"
answered_definition=0
answered_hover=0
while :; do
  length=
  while IFS= read -r line; do
    line=$(printf '%s' "$line" | tr -d '\r')
    [ -z "$line" ] && break
    case "$line" in Content-Length:*) length=${line#Content-Length: } ;; esac
  done
  [ -n "$length" ] || exit 0
  body=$(dd bs=1 count="$length" 2>/dev/null)
  id=$(printf '%s' "$body" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$body" in
    *'"method":"initialize"'*)
      result='{"capabilities":{"hoverProvider":true,"definitionProvider":true}}' ;;
    *'"method":"textDocument/definition"'*)
      if [ "$answered_definition" = 0 ]; then
        answered_definition=1
        result='{"uri":"file:///tmp/dryguard-fake/Ledger.swift","range":{"start":{"line":0,"character":7},"end":{"line":0,"character":13}}}'
      else
        result=null
      fi ;;
    *'"method":"textDocument/hover"'*)
      if [ "$answered_hover" = 0 ]; then
        answered_hover=1
        result='{"contents":{"kind":"markdown","value":"```swift\nstruct Ledger\n```"}}'
      else
        result=null
      fi ;;
    *'"method":"workspace/synchronize"'*|*'"method":"shutdown"'*)
      result=null ;;
    *)
      continue ;;
  esac
  payload=$(printf '{"jsonrpc":"2.0","id":%s,"result":%s}' "$id" "$result")
  printf 'Content-Length: %s\r\n\r\n%s' "${#payload}" "$payload"
done
"#;

    #[test]
    #[cfg(unix)]
    fn test_swift_type_name_at_the_same_position_is_asked_once_per_cache() {
        use crate::lsp::{Client, ServerCommand, WorkspaceRoot};
        use crate::syntax::chunk::{FileChunks, TestFunctions};
        use crate::syntax::tree::SyntaxTree;
        use crate::test_support::repository_path;

        // 同じ型の 2 つのメソッドは、どちらも囲む型の名前（同じ位置）を型名として持つ
        let source = "struct Ledger {\n    func open() {\n        print(1)\n    }\n    func close() {\n        print(2)\n    }\n}\n";
        let path = repository_path("tests/fixtures/swift-lsp/Sources/Shop/Ledger.swift");
        let tree = SyntaxTree::from_source(source, Grammar::Swift).expect("木にできる");
        let chunks = FileChunks::from_tree(&tree, &path, TestFunctions::Excluded);
        let [open, close] = chunks.chunks() else {
            panic!("メソッドが 2 つ切り出せる");
        };
        let document = SourceDocument::new(&path, source.to_owned()).expect("ドキュメントにできる");
        let root = WorkspaceRoot::enclosing(std::slice::from_ref(&path)).expect("根を決められる");
        let server = ServerCommand::new(
            "sh",
            vec!["-c".to_owned(), SWIFT_SERVER_ANSWERING_ONCE.to_owned()],
            Vec::new(),
        );
        let mut session = Client::start(&server)
            .expect("起動できる")
            .handshake(&root)
            .expect("握手できる");
        session.open_document(&document).expect("開かせられる");

        let mut cache = SwiftDeclarationCache::default();
        let first =
            swift_traced_type_names_of(&mut session, &mut cache, &document, open.type_references())
                .expect("往復できる");
        let second = swift_traced_type_names_of(
            &mut session,
            &mut cache,
            &document,
            close.type_references(),
        )
        .expect("往復できる");
        // 対照: 新しいキャッシュで尋ね直すと、フェイクはもう答えない
        let asked_again = swift_traced_type_names_of(
            &mut session,
            &mut SwiftDeclarationCache::default(),
            &document,
            close.type_references(),
        )
        .expect("往復できる");

        let declared_names = |traced: &TracedTypeNames| {
            traced
                .declared()
                .iter()
                .map(|declaration| declaration.name().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(declared_names(&first), vec!["Ledger"]);
        assert_eq!(declared_names(&second), vec!["Ledger"]);
        assert_eq!(
            asked_again.unopened_reason_of("Ledger"),
            Some(UnopenedReason::NoSwiftDefinitionSite)
        );
    }

    #[test]
    fn test_swift_standard_library_declarations_in_different_generated_directories_are_the_same() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-standard");
        let from_use = fixture.declaration(
            "sourcekit-lsp/GeneratedInterfaces/123/Swift.Math.Integers.swiftinterface",
            Some("import Swift\npublic struct Int {}\n"),
        );
        let from_alias = fixture.declaration(
            "sourcekit-lsp/GeneratedInterfaces/456/Swift.Math.Integers.swiftinterface",
            Some("import Swift\npublic struct Int {}\npublic struct Extra {}\n"),
        );
        // 従来の標準ライブラリの照合は、ファイル名と位置だけで行う。
        let mut cache = SwiftDeclarationCache::default();
        assert_eq!(
            cache.declared_resolution_of(&from_use),
            cache.declared_resolution_of(&from_alias)
        );
    }

    /// 宣言の場所を引いた答えで、末尾の名前がどこに宣言されていたか。
    fn scope_of(
        cache: &mut SwiftDeclarationCache,
        site: &DeclarationSite,
    ) -> SwiftDeclarationScope {
        let SwiftTypeResolution::Declared { declaration, .. } = cache.declared_resolution_of(site)
        else {
            panic!("宣言の場所は Declared になる");
        };
        declaration.scope
    }

    const NESTING_SOURCE: &str =
        "import Swift\npublic struct Date {\n  public struct Style {}\n}\n";

    #[test]
    fn test_swift_generated_interface_declaration_is_file_level_only_when_unindented() {
        let fixture = SwiftInterfaceFixtures::new("swift-file-level-generated");
        let mut cache = SwiftDeclarationCache::default();
        let top = fixture.site(
            "sourcekit-lsp/GeneratedInterfaces/1/FoundationEssentials.swiftinterface",
            Some(NESTING_SOURCE),
            2,
            "public struct ",
        );
        let nested = fixture.site(
            "sourcekit-lsp/GeneratedInterfaces/1/FoundationEssentials.swiftinterface",
            None,
            3,
            "  public struct ",
        );

        assert_eq!(scope_of(&mut cache, &top), SwiftDeclarationScope::FileLevel);
        assert_eq!(scope_of(&mut cache, &nested), SwiftDeclarationScope::Nested);
    }

    #[test]
    fn test_swift_standard_generated_interface_preserves_nested_scope_and_identity() {
        let fixture = SwiftInterfaceFixtures::new("swift-standard-nested");
        let mut cache = SwiftDeclarationCache::default();
        let index = |directory, extra: &str| {
            let source =
                format!("public struct String {{\n  public struct Index {{}}\n}}\n{extra}");
            fixture.site(
                &format!("sourcekit-lsp/GeneratedInterfaces/{directory}/Swift.swiftinterface"),
                Some(&source),
                2,
                "  public struct ",
            )
        };
        let first = index(1, "");
        let second = index(2, "public struct Int {}\n");
        assert_eq!(scope_of(&mut cache, &first), SwiftDeclarationScope::Nested);
        assert_eq!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_user_source_declaration_is_file_level_only_directly_under_the_file() {
        let fixture = SwiftInterfaceFixtures::new("swift-file-level-source");
        let mut cache = SwiftDeclarationCache::default();
        let source = "struct Ledger {\n    struct Entry {}\n}\n";
        let top = fixture.site("Sources/Shop/Ledger.swift", Some(source), 1, "struct ");
        let nested = fixture.site("Sources/Shop/Ledger.swift", None, 2, "    struct ");

        assert_eq!(scope_of(&mut cache, &top), SwiftDeclarationScope::FileLevel);
        assert_eq!(scope_of(&mut cache, &nested), SwiftDeclarationScope::Nested);
    }

    #[test]
    fn test_swift_unknown_declaration_scope_for_broken_missing_or_unmatched_source() {
        let fixture = SwiftInterfaceFixtures::new("swift-unknown-scope");
        let mut cache = SwiftDeclarationCache::default();
        let broken = fixture.declaration("Broken.swift", Some("struct A {\npublic struct B {}\n"));
        let missing = fixture.declaration("Missing.swift", None);
        let inside_name = fixture.site("Valid.swift", Some(NESTING_SOURCE), 2, "public struct D");
        for site in [broken, missing, inside_name] {
            assert_eq!(
                scope_of(&mut cache, &site),
                SwiftDeclarationScope::Unknown,
                "{site:?}"
            );
        }
        let valid = fixture.declaration("Valid.swift", None);
        assert_eq!(
            scope_of(&mut cache, &valid),
            SwiftDeclarationScope::FileLevel
        );
    }

    #[test]
    fn test_swift_toolchain_interface_declaration_scope_is_unknown() {
        // 生成インタフェースでない `.swiftinterface` は、字下げなしの宣言でも直下と言わない
        let fixture = SwiftInterfaceFixtures::new("swift-file-level-toolchain");
        let mut cache = SwiftDeclarationCache::default();
        let site = fixture.site(
            "usr/lib/swift/linux/Foundation.swiftmodule/x86_64-unknown-linux-gnu.swiftinterface",
            Some(NESTING_SOURCE),
            2,
            "public struct ",
        );

        assert_eq!(scope_of(&mut cache, &site), SwiftDeclarationScope::Unknown);
    }

    /// 実ファイルで内容の照合と、読めない場所のフォールバックを確かめる。
    struct SwiftInterfaceFixtures(PathBuf);

    impl SwiftInterfaceFixtures {
        fn new(test: &str) -> Self {
            let root = std::env::temp_dir().join(format!("dryguard-{}-{test}", std::process::id()));
            std::fs::create_dir(&root).expect("一時ディレクトリを作れる");
            Self(root)
        }

        fn declaration(&self, relative: &str, source: Option<&str>) -> DeclarationSite {
            self.site(relative, source, 2, "public struct ")
        }

        fn site(
            &self,
            relative: &str,
            source: Option<&str>,
            row: usize,
            prefix: &str,
        ) -> DeclarationSite {
            let path = self.0.join(relative);
            if let Some(source) = source {
                std::fs::create_dir_all(path.parent().expect("親ディレクトリがある"))
                    .expect("生成先ディレクトリを作れる");
                std::fs::write(&path, source).expect("インタフェースを書ける");
            }
            let line = crate::line_number::LineNumber::new(row).expect("正の行番号");
            let position = SourcePosition::from_preceding_text(line, prefix);
            DeclarationSite::new(&path, position).expect("絶対パス")
        }
    }

    impl Drop for SwiftInterfaceFixtures {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const FIRST_SWIFT_INTERFACE: &str =
        "sourcekit-lsp/GeneratedInterfaces/123/Framework.swiftinterface";
    const SECOND_SWIFT_INTERFACE: &str =
        "sourcekit-lsp/GeneratedInterfaces/456/Framework.swiftinterface";
    const SWIFT_INTERFACE_SOURCE: &str = "import Swift\npublic struct Process {}\n";

    const STANDARD_GENERATED_INTERFACE: &str =
        "sourcekit-lsp/GeneratedInterfaces/123/Swift.Misc.swiftinterface";
    const BUILTIN_ALIAS_SOURCE: &str = "import SwiftShims\npublic typealias AnyObject\n";
    const ALIAS_PREFIX: &str = "public typealias ";

    #[test]
    fn test_swift_builtin_alias_site_is_the_any_object_line_of_a_generated_standard_library_interface()
     {
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-matched");
        let site = fixture.site(
            STANDARD_GENERATED_INTERFACE,
            Some(BUILTIN_ALIAS_SOURCE),
            2,
            ALIAS_PREFIX,
        );

        assert!(SwiftDeclarationCache::default().is_builtin_alias_site(&site));
    }

    #[test]
    fn test_swift_builtin_alias_site_excludes_the_start_of_the_file() {
        // sourcekit-lsp 6.4.2 は宣言の代わりにファイルの先頭を返すことがある
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-start");
        let site = fixture.site(
            STANDARD_GENERATED_INTERFACE,
            Some("public typealias AnyObject\n"),
            1,
            "",
        );

        assert!(!SwiftDeclarationCache::default().is_builtin_alias_site(&site));
    }

    #[test]
    fn test_swift_builtin_alias_site_excludes_toolchain_interfaces() {
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-toolchain");
        let site = fixture.site(
            "toolchain/Swift.swiftmodule/x86_64-unknown-linux-gnu.swiftinterface",
            Some(BUILTIN_ALIAS_SOURCE),
            2,
            ALIAS_PREFIX,
        );

        assert!(!SwiftDeclarationCache::default().is_builtin_alias_site(&site));
    }

    #[test]
    fn test_swift_builtin_alias_site_excludes_modules_other_than_the_standard_library() {
        // 利用者に書けない `Builtin` の右辺は、標準ライブラリだから言える
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-framework");
        let site = fixture.site(
            "sourcekit-lsp/GeneratedInterfaces/123/Foundation.swiftinterface",
            Some(BUILTIN_ALIAS_SOURCE),
            2,
            ALIAS_PREFIX,
        );

        assert!(!SwiftDeclarationCache::default().is_builtin_alias_site(&site));
    }

    #[test]
    fn test_swift_builtin_alias_site_excludes_columns_outside_the_line() {
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-column");
        let beyond_the_line = format!("{ALIAS_PREFIX}AnyObject{}", " ".repeat(80));
        let site = fixture.site(
            STANDARD_GENERATED_INTERFACE,
            Some(BUILTIN_ALIAS_SOURCE),
            2,
            &beyond_the_line,
        );

        assert!(!SwiftDeclarationCache::default().is_builtin_alias_site(&site));
    }

    #[test]
    fn test_swift_builtin_alias_site_excludes_unreadable_interfaces() {
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-unreadable");
        let site = fixture.site(STANDARD_GENERATED_INTERFACE, None, 2, ALIAS_PREFIX);

        assert!(!SwiftDeclarationCache::default().is_builtin_alias_site(&site));
    }

    #[test]
    fn test_swift_builtin_alias_site_excludes_aliases_with_a_right_side_or_other_names() {
        let fixture = SwiftInterfaceFixtures::new("swift-builtin-alias-lines");
        let mut cache = SwiftDeclarationCache::default();
        for (relative, source) in [
            (
                "sourcekit-lsp/GeneratedInterfaces/1/Swift.swiftinterface",
                "import SwiftShims\npublic typealias AnyObject = Builtin.AnyObject\n",
            ),
            (
                "sourcekit-lsp/GeneratedInterfaces/2/Swift.swiftinterface",
                "import SwiftShims\npublic typealias PlaygroundQuickLook\n",
            ),
        ] {
            let site = fixture.site(relative, Some(source), 2, ALIAS_PREFIX);
            assert!(!cache.is_builtin_alias_site(&site), "{source}");
        }
    }

    #[test]
    fn test_swift_generated_interface_identifies_equal_contents_across_directories() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-equal");
        let first = fixture.declaration(FIRST_SWIFT_INTERFACE, Some(SWIFT_INTERFACE_SOURCE));
        let second = fixture.declaration(SECOND_SWIFT_INTERFACE, Some(SWIFT_INTERFACE_SOURCE));
        let mut cache = SwiftDeclarationCache::default();

        assert_eq!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_generated_interface_different_contents_do_not_identify_the_same_type() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-different");
        let first = fixture.declaration(FIRST_SWIFT_INTERFACE, Some(SWIFT_INTERFACE_SOURCE));
        let second = fixture.declaration(
            SECOND_SWIFT_INTERFACE,
            Some("import Swift\npublic struct Process {}\npublic struct Extra {}\n"),
        );
        let mut cache = SwiftDeclarationCache::default();

        assert_ne!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_generated_interface_different_filenames_do_not_identify_the_same_type() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-modules");
        let first = fixture.declaration(FIRST_SWIFT_INTERFACE, Some(SWIFT_INTERFACE_SOURCE));
        let second = fixture.declaration(
            "sourcekit-lsp/GeneratedInterfaces/456/Other.swiftinterface",
            Some(SWIFT_INTERFACE_SOURCE),
        );
        let mut cache = SwiftDeclarationCache::default();

        assert_ne!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_generated_interface_different_declaration_positions_remain_distinct() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-positions");
        let source = "import Swift\npublic struct Process {}; public struct Pipe {}\npublic struct File {}\n";
        let first = fixture.declaration(FIRST_SWIFT_INTERFACE, Some(source));
        let later_column = fixture.site(
            SECOND_SWIFT_INTERFACE,
            Some(source),
            2,
            "public struct Process {}; public struct ",
        );
        let later_line = fixture.site(SECOND_SWIFT_INTERFACE, None, 3, "public struct ");
        let mut cache = SwiftDeclarationCache::default();

        assert_ne!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&later_column)
        );
        assert_ne!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&later_line)
        );
    }

    #[test]
    fn test_swift_generated_interface_positions_outside_line_text_keep_the_original_site() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-invalid-positions");
        let source = "import Swift\r\n🦀X\r\n";
        fixture.declaration(FIRST_SWIFT_INTERFACE, Some(source));
        fixture.declaration(SECOND_SWIFT_INTERFACE, Some(source));
        let mut cache = SwiftDeclarationCache::default();

        for (row, prefix) in [(100, ""), (2, "abcd"), (2, "abc"), (2, "a"), (3, "")] {
            let first = fixture.site(FIRST_SWIFT_INTERFACE, None, row, prefix);
            let second = fixture.site(SECOND_SWIFT_INTERFACE, None, row, prefix);

            assert_ne!(
                cache.declared_resolution_of(&first),
                cache.declared_resolution_of(&second),
                "line {row}, UTF-16 column {}",
                prefix.len()
            );
        }
    }

    #[test]
    fn test_swift_generated_interface_accepts_utf16_position_after_a_surrogate_pair() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-utf16");
        let source = "import Swift\r\n/* 🦀 */ public struct Process {}\r\n";
        let prefix = "/* 🦀 */ public struct ";
        let first = fixture.site(FIRST_SWIFT_INTERFACE, Some(source), 2, prefix);
        let second = fixture.site(SECOND_SWIFT_INTERFACE, Some(source), 2, prefix);
        let mut cache = SwiftDeclarationCache::default();

        assert_eq!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_generated_interface_without_a_readable_file_keeps_the_original_site() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-unreadable");
        let first = fixture.declaration(FIRST_SWIFT_INTERFACE, None);
        let second = fixture.declaration(SECOND_SWIFT_INTERFACE, None);
        let mut cache = SwiftDeclarationCache::default();

        assert_ne!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_generated_interface_locations_outside_the_generated_layout_keep_the_original_site()
     {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-layout");
        let mut cache = SwiftDeclarationCache::default();
        for pattern in [
            "toolchain/Framework.swiftmodule/{id}/Framework.swiftinterface",
            "repo/GeneratedInterfaces/{id}/Framework.swiftinterface",
            "sourcekit-lsp/OtherInterfaces/{id}/Framework.swiftinterface",
            "sourcekit-lsp/GeneratedInterfaces/hash-{id}/Framework.swiftinterface",
            "sourcekit-lsp/GeneratedInterfaces/{id}/nested/Framework.swiftinterface",
            "sourcekit-lsp/GeneratedInterfaces/{id}/Framework.swift",
        ] {
            let first = fixture.declaration(
                &pattern.replace("{id}", "123"),
                Some(SWIFT_INTERFACE_SOURCE),
            );
            let second = fixture.declaration(
                &pattern.replace("{id}", "456"),
                Some(SWIFT_INTERFACE_SOURCE),
            );

            assert_ne!(
                cache.declared_resolution_of(&first),
                cache.declared_resolution_of(&second),
                "{pattern}"
            );
        }
    }

    #[test]
    fn test_swift_generated_interface_file_start_does_not_identify_a_declaration() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-file-start");
        let first = fixture.site(FIRST_SWIFT_INTERFACE, Some(SWIFT_INTERFACE_SOURCE), 1, "");
        let second = fixture.site(SECOND_SWIFT_INTERFACE, Some(SWIFT_INTERFACE_SOURCE), 1, "");
        let mut cache = SwiftDeclarationCache::default();

        assert_ne!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_generated_interface_declaration_later_in_the_first_line_is_identified() {
        let fixture = SwiftInterfaceFixtures::new("swift-interface-first-line");
        let source = "public struct Process {}\n";
        let first = fixture.site(FIRST_SWIFT_INTERFACE, Some(source), 1, "public struct ");
        let second = fixture.site(SECOND_SWIFT_INTERFACE, Some(source), 1, "public struct ");
        let mut cache = SwiftDeclarationCache::default();

        assert_eq!(
            cache.declared_resolution_of(&first),
            cache.declared_resolution_of(&second)
        );
    }

    #[test]
    fn test_swift_alias_is_read_from_generated_interfaces_but_not_from_toolchain_interfaces() {
        // ツールチェーンのインタフェースは右辺をモジュールで修飾する（`Swift::Decodable`）ので、
        // 直接書いた `Decodable` と綴りが食い違う
        let source = "import Glibc\n\npublic func === (lhs: Int, rhs: Int) -> Bool\n\n/// doc\npublic typealias TimeInterval = Double\n\npublic func f() -> Int\n";
        let site_in = |path: &str| {
            let position = SourcePosition::from_preceding_text(
                crate::line_number::LineNumber::new(6).expect("正の行番号"),
                "public typealias ",
            );
            DeclarationSite::new(std::path::Path::new(path), position).expect("絶対パス")
        };

        let generated =
            site_in("/tmp/sourcekit-lsp/GeneratedInterfaces/111/Foundation.swiftinterface");
        let toolchain = site_in(
            "/toolchain/usr/lib/swift/linux/Foundation.swiftmodule/x86_64-unknown-linux-gnu.swiftinterface",
        );

        assert!(swift_alias_source_of(&generated, source).is_some());
        assert!(swift_alias_source_of(&toolchain, source).is_none());
        // 対照: 利用者のソースはファイル全体を読む。根が ERROR の木では許可リストが開かせない
        let user = site_in("/repo/Sources/Shop/Money.swift");
        assert!(swift_alias_source_of(&user, source).is_none());
        assert!(
            swift_alias_source_of(&user, "\n\n\n\n\npublic typealias TimeInterval = Double\n")
                .is_some()
        );
    }

    #[test]
    fn test_swift_alias_spelling_is_read_after_modifiers() {
        assert!(is_swift_alias_spelling("typealias Money = Int"));
        // sourcekit-lsp 6.4.2 は修飾子ごと綴る。先頭だけを見るとエイリアスでないと読む
        assert!(is_swift_alias_spelling("public typealias Cost = Double"));
        assert!(is_swift_alias_spelling("typealias Holder.Inner = Int"));
        assert!(!is_swift_alias_spelling(
            "@frozen struct Int : FixedWidthInteger, SignedInteger"
        ));
        // 右辺の後ろに同じ語が現れても、宣言の字句としては読まない
        assert!(!is_swift_alias_spelling(
            "struct Wrapper<T> where T == typealias"
        ));
        // 先頭の行の後ろに続く doc の本文の語は拾わない
        assert!(!is_swift_alias_spelling(
            "struct Ledger\nWraps a typealias over Int"
        ));
    }

    #[test]
    fn test_swift_alias_depth_limit_counts_the_chain_and_the_cached_depth_together() {
        assert!(!exceeds_alias_depth(MAXIMUM_ALIAS_DEPTH - 1, 1));
        assert!(exceeds_alias_depth(MAXIMUM_ALIAS_DEPTH, 1));
        // キャッシュした展開を別の連鎖の途中で使うときも、段数の和で決める
        assert!(!exceeds_alias_depth(MAXIMUM_ALIAS_DEPTH - 3, 3));
        assert!(exceeds_alias_depth(MAXIMUM_ALIAS_DEPTH - 2, 3));
    }

    #[test]
    fn test_unselected_impls_prefer_the_untraced_candidate_over_unreadable_files() {
        let unselected = UnselectedImpls {
            untraced: Some(UnopenedReason::NoDefinitionSite),
            has_unreadable_file: true,
            has_unreadable_site: true,
            has_skipped_impl: true,
        };
        assert_eq!(unselected.reason_with(0), UnopenedReason::NoDefinitionSite);
    }

    #[test]
    fn test_unselected_impls_report_unreadable_files_before_unreadable_sites() {
        let unselected = UnselectedImpls {
            has_unreadable_file: true,
            has_unreadable_site: true,
            ..UnselectedImpls::default()
        };
        assert_eq!(
            unselected.reason_with(0),
            UnopenedReason::UnreadableDeclaringDocument
        );
        let unselected = UnselectedImpls {
            has_unreadable_site: true,
            ..UnselectedImpls::default()
        };
        assert_eq!(
            unselected.reason_with(0),
            UnopenedReason::UnreadableImplementation
        );
    }

    #[test]
    fn test_unselected_impls_are_complete_only_without_any_impl_left_unmatched() {
        assert!(UnselectedImpls::default().is_complete(), "対照");
        for incomplete in [
            UnselectedImpls {
                untraced: Some(UnopenedReason::UnopenableAlias),
                ..UnselectedImpls::default()
            },
            UnselectedImpls {
                has_unreadable_file: true,
                ..UnselectedImpls::default()
            },
            UnselectedImpls {
                has_unreadable_site: true,
                ..UnselectedImpls::default()
            },
            UnselectedImpls {
                has_skipped_impl: true,
                ..UnselectedImpls::default()
            },
        ] {
            assert!(!incomplete.is_complete(), "{incomplete:?}");
        }
    }

    /// 使用側 `used` の投影について、候補 `candidates` を束縛した結果（どれも一致した扱い）。
    fn bindings_of(used: &str, candidates: &[&str]) -> Vec<(RustImplBinding, usize)> {
        let position = used
            .find("<Self")
            .map(|start| {
                let name = start + used[start..].find(">::").expect("投影がある") + 3;
                SourcePosition::from_preceding_text(
                    crate::line_number::LineNumber::from_index(0),
                    &used[..name],
                )
            })
            .expect("投影がある");
        let projection = RustQualifiedProjection::from_source(used, position).expect("読める");
        candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let candidate = RustImplCandidate::candidates_of(candidate)
                    .pop()
                    .expect("候補を読める");
                (
                    candidate.binding_with(&projection).expect("一致する"),
                    index,
                )
            })
            .collect()
    }

    #[test]
    fn test_unselected_impls_choose_the_variables_only_match_over_a_blanket_impl() {
        let selected = bindings_of(
            "impl Bytes { fn f(x: <Self as Every>::Out) {} }",
            &[
                "impl<T> Every for T { type Out = u8; }",
                "impl Every for Bytes { type Out = u16; }",
            ],
        );
        let (_, chosen) = UnselectedImpls {
            has_skipped_impl: true,
            ..UnselectedImpls::default()
        }
        .chosen_from(selected)
        .expect("型変数だけの当てはめは確実に当てはまる");
        assert_eq!(chosen, 1);
    }

    #[test]
    fn test_unselected_impls_choose_a_concrete_match_only_when_every_impl_was_matched() {
        let used = "impl Holder<u8> { fn f(x: <Self as Other>::Item) {} }";
        let candidate = ["impl<X> Other for Holder<X> { type Item = X; }"];
        assert!(
            UnselectedImpls::default()
                .chosen_from(bindings_of(used, &candidate))
                .is_ok(),
            "対照"
        );
        assert_eq!(
            UnselectedImpls {
                has_skipped_impl: true,
                ..UnselectedImpls::default()
            }
            .chosen_from(bindings_of(used, &candidate))
            .err(),
            Some(UnopenedReason::UnresolvedAssociatedType)
        );
        assert_eq!(
            UnselectedImpls {
                has_unreadable_file: true,
                ..UnselectedImpls::default()
            }
            .chosen_from(bindings_of(used, &candidate))
            .err(),
            Some(UnopenedReason::UnreadableDeclaringDocument)
        );
    }

    #[test]
    fn test_unselected_impls_with_two_variables_only_matches_are_unresolved() {
        let selected = bindings_of(
            "impl<T> Holder<T> { fn f(x: <Self as Other>::Item) {} }",
            &[
                "impl<X> Other for Holder<X> { type Item = X; }",
                "impl<Y> Other for Holder<Y> { type Item = u8; }",
            ],
        );
        assert_eq!(
            UnselectedImpls::default().chosen_from(selected).err(),
            Some(UnopenedReason::UnresolvedAssociatedType)
        );
    }

    #[test]
    fn test_unselected_impls_with_two_matches_are_unresolved_even_with_untraced_candidates() {
        let unselected = UnselectedImpls {
            untraced: Some(UnopenedReason::NoDefinitionSite),
            ..UnselectedImpls::default()
        };
        assert_eq!(
            unselected.reason_with(2),
            UnopenedReason::UnresolvedAssociatedType
        );
        assert_eq!(
            UnselectedImpls::default().reason_with(0),
            UnopenedReason::UnresolvedAssociatedType
        );
    }

    #[test]
    fn test_declared_type_of_an_alias_declaration_is_the_spelling_on_its_right() {
        assert_eq!(
            declared_type_of("type Amount = number"),
            DeclaredAlias::Opened("number".to_owned())
        );
    }

    #[test]
    fn test_declared_type_of_an_alias_of_a_function_type_keeps_the_whole_type() {
        // `=>` を右辺の区切りと取り違えると、`(value: string)` だけが残る
        assert_eq!(
            declared_type_of("type Handler = (value: string) => number"),
            DeclaredAlias::Opened("(value: string) => number".to_owned())
        );
    }

    #[test]
    fn test_declared_type_of_an_alias_written_over_lines_keeps_every_line() {
        // オブジェクト型はサーバが複数行に展開して返す。1 行目で打ち切ると型が変わる
        assert_eq!(
            declared_type_of("type Shape = {\n    id: string;\n}"),
            DeclaredAlias::Opened("{\n    id: string;\n}".to_owned())
        );
    }

    #[test]
    fn test_declared_type_of_an_interface_declaration_is_not_read_as_an_alias() {
        // 対照は最初のテスト。`interface` には右辺が無いので、開く先が無い
        assert_eq!(
            declared_type_of("interface User"),
            DeclaredAlias::NotAnAlias
        );
    }

    #[test]
    fn test_declared_type_of_a_class_declaration_is_not_read_as_an_alias() {
        assert_eq!(declared_type_of("class Invoice"), DeclaredAlias::NotAnAlias);
    }

    #[test]
    fn test_declared_type_of_an_alias_taking_type_arguments_cannot_be_opened() {
        // 対照は 1 つ上のテスト（`interface`）。**右辺はある**ので、開けなかったのと
        // 開く先が無いのを同じにすると、綴りのまま比べた結果を答えとして出してしまう。
        // 右辺を `Box<string>` の位置へ差し込むと `{ value: T; }<string>` になるので、
        // 型引数の当てはめには型そのものの構文解析が要る
        assert_eq!(
            declared_type_of("type Box<T> = { value: T; }"),
            DeclaredAlias::Unopenable
        );
    }

    #[test]
    fn test_declared_type_of_a_name_that_only_starts_with_the_keyword_is_not_read_as_an_alias() {
        // `type` を語として見ないと、`typeof` で始まる綴りを開いてしまう
        assert_eq!(
            declared_type_of("typeof rate = number"),
            DeclaredAlias::NotAnAlias
        );
    }

    #[test]
    fn test_declared_type_of_an_alias_without_a_right_hand_side_cannot_be_opened() {
        // 空の綴りを解決結果にすると、差し込んだ先の型が消える。**エイリアスではある**ので、
        // 綴りのまま比べてよい `interface` とは分ける
        assert_eq!(
            declared_type_of("type Amount = "),
            DeclaredAlias::Unopenable
        );
    }

    #[test]
    fn test_resolved_types_answer_only_for_the_names_they_were_given() {
        let resolved = ResolvedTypes::new([("Amount".to_owned(), "number".to_owned())]);

        assert_eq!(resolved.resolved_of("Amount"), Some("number"));
        assert_eq!(resolved.resolved_of("Total"), None);
    }
}
