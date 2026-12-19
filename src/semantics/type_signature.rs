//! hover が返した綴りを、単一化の可否を比べられる形へ直す。
//!
//! 綴りそのまま（`signature text`）と、正規化した形（`type signature`）を分けている
//! (`rules/naming.md`「このツールの語彙を固定する」)。**綴りのまま比べると、
//! 引数名や型変数名が違うだけのペアが別物になる。**
//!
//! **綴りを型の構造として読むのは `syntax::type_structure`。** ここが持つのは、
//! hover の接頭辞を落として型 1 つ分の綴りへ寄せるところと、エイリアスを差し込む順序、
//! それに取れなかったときの答えの作り分け。
//!
//! **綴りを直す部分は LSP を呼ばない**ので、サーバが無くても確かめられる
//! (`rules/tdd.md`「`lsp` は『応答を受け取ってから先』を切り出す」)。
//! サーバに尋ねるのは [`type_signature_outcome_of`] だけで、そこは
//! `tests/semantics.rs` が実サーバで見る。

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use crate::lsp::{ClientError, HoverOutcome, Session, SignatureText, SourceDocument};
use crate::semantics::resolved_type::{
    QualifiedTypeName, ResolvedTypes, RustDeclarationCache, SwiftDeclarationCache, TracedTypeNames,
    TypeDeclaration, UnopenedReason, java_traced_type_names_of, rust_traced_type_names_of,
    swift_traced_type_names_of, swift_type_reason_of,
};
use crate::source_position::SourcePosition;
use crate::syntax::chunk::{AnnotatedPositions, OverloadDeclaration, TypeAnnotation};
use crate::syntax::java_callable::{JavaCallable, JavaEnclosingType};
use crate::syntax::java_qualified_name::ends_with_segments;
use crate::syntax::rust_callable::RustCallable;
use crate::syntax::swift_callable::{SwiftCallable, SwiftEnclosingType};
use crate::syntax::type_reference::TypeReference;
use crate::syntax::type_spelling::{names_only_types, substituted_spelling_of, type_name_spans_of};
use crate::syntax::type_structure::{Callable, SignatureKind, TypeStructure};

/// 綴りの末尾に付く、隠れているオーバーロードの件数の要約を開く印。
const OVERLOAD_COUNT_PREFIX: &str = "(+";

/// 件数の後ろに続く語。複数形は末尾の `s` だけが違う。
const OVERLOAD_COUNT_UNIT: &str = "overload";

/// 複数形の末尾。
const PLURAL_SUFFIX: char = 's';

/// オーバーロードされていない名前で呼べる、型シグネチャの本数。
const ALONE: NonZeroUsize = NonZeroUsize::MIN;

/// 構築シグネチャの宣言形を導く語（`constructor Result(value: string): Result`）。
const CONSTRUCTOR_KEYWORD: &str = "constructor";

/// 構築シグネチャの値形を導く語（`new (value: string) => Result`）。
const NEW_KEYWORD: &str = "new";

/// アクセサの綴りを導く接頭辞（`(getter) Holder.value: string`）と、
/// その接頭辞が言っている読み書きの向き。
///
/// **この一覧は増えない。** TypeScript のアクセサは `get` / `set` の 2 つで尽きる
/// （`signature_kind_of` が `constructor` / `new` の 2 つだけを見ているのと同じ形）。
/// 残る risk は綴りが増えることではなく**サーバが綴りを変えること**なので、
/// `rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」が前提にしている
/// 「一覧は文法が持つ形の数だけ増え続ける」に当たらない。
///
/// **向きを接頭辞と一緒に持つ。** 見分けた後に向きを引き直すと、接頭辞の一覧と
/// 向きの一覧を 2 つ揃えることになり、片方だけが増えうる。
///
/// **Why not（呼べる型として読んでよい接頭辞の許可リストにする）**: 漏れは偽陰性側へ
/// 倒れるが、`function` / `const` / `(method)` / `(property)` … を並べることになり、
/// [`SplitSignature::from_spelling`] が接頭辞を列挙しないと決めた理由とぶつかる。
const ACCESSOR_PREFIXES: [(&str, AccessorAccess); 2] = [
    ("(getter)", AccessorAccess::Read),
    ("(setter)", AccessorAccess::Written),
];

/// どこで書かれても同じ型を指す綴り。
///
/// TypeScript の文法が持つ組み込みの型で、**宣言を辿らずに意味が決まる**。
///
/// **綴りの側だけで一覧にする。** tree-sitter が返すノードの種別は組み込みの型かどうかと
/// 一致しない（`string` は `predefined_type`、`null` / `undefined` は `literal_type`、
/// `bigint` は `type_identifier`）うえ、**どれがどれかは grammar の版で動く**。
/// `syntax::type_structure` は `predefined_type` も型名として返すので、
/// 辿る相手から外すのはここ。
const PREDEFINED_TYPES: [&str; 12] = [
    "any",
    "bigint",
    "boolean",
    "never",
    "null",
    "number",
    "object",
    "string",
    "symbol",
    "undefined",
    "unknown",
    "void",
];

/// サーバに型シグネチャを尋ねた結果。
///
/// **「取れなかった」を 1 つにまとめない。** どれなのかで**利用者が次に試すことが違う**
/// （サーバを替える / そのチャンクを諦める / dryguard 側の穴）
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeSignatureOutcome {
    /// チャンクの型を揃えて正規化できた。
    Normalized(OverloadSet),
    /// サーバが数えた本数と、揃えられた本数が食い違う。
    ///
    /// **綴り 1 本を答えにしない。** hover はオーバーロードされた関数について 1 本しか
    /// 返さず、残りは件数の要約になる。揃っていない集合を比べると、**隠れている
    /// オーバーロードが違う 2 つを単一化可能と答える**ことがある
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    OverloadSetMiscounted {
        /// サーバが数えた本数。
        ///
        /// **0 にはならない。** 綴られている 1 本と、要約が数えた本数の和なので、
        /// 数えた結果が 0 になる綴りは存在しない
        /// (`rules/coding.md`「生成時に検証し、不正な値を存在させない」)。
        counted: NonZeroUsize,
        /// こちらが揃えられた本数。
        found: usize,
    },
    /// サーバがその位置に型を持たなかった。
    NoTypeThere,
    /// hover の応答を `lsp` が読めなかった。
    UnreadableHover,
    /// 尋ねるたびにサーバが作業を始めるので、hover の答えが落ち着かなかった。
    ///
    /// **途中の綴りを答えにしない。** 読み込み前の hover は推論された型に `any` を綴るので、
    /// そのまま正規化すると比較まで進み、**中身の違う 2 つが単一化可能に出る**（偽陽性）
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    ServerStillWorking,
    /// 綴りは返ったが、[`normalized_outcome_of`] が読み解けなかった。
    UnreadableSignature,
    /// サーバが hover を提供していない。
    HoverNotProvided,
    /// そのチャンクの hover の綴りを読む側が、dryguard にまだ無い。hover は尋ねていない。
    /// 今は Java の、名前で言える型に囲まれていないメンバー（匿名クラス・enum 定数の本体）。
    ///
    /// **[`TypeSignatureOutcome::UnreadableSignature`] と混ぜない。** あちらは綴りが返った
    /// うえで読み解けなかったもので、利用者はサーバの綴りを疑う。こちらは
    /// **dryguard 側の未対応**で、どのサーバに替えても変わらない。
    NoSignatureReader,
    /// **比較に残る綴りに現れる**型名を開けなかった。
    ///
    /// **綴りのまま比べた結果を出さない。** 開けていれば重なったかもしれないので、
    /// 「単一化不能」として出すと確かめられなかったことを答えにしてしまう。
    ///
    /// **開けなかった型名が比較に残る綴りに現れなければ、ここには来ない**
    /// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
    /// 開けたかどうかは、そのシグネチャの比較に効いたときだけ答えを変える。
    UnopenedTypeName {
        /// 開けなかった理由。
        reason: UnopenedReason,
    },
    /// **比較に残る綴りに現れる**型名を、そもそも尋ねていない。
    ///
    /// 宣言の場所を尋ねる問い合わせ（TypeScript は `typeDefinition`、Rust は `definition`）は
    /// **ソースの 1 点を指して**尋ねるので、
    /// 尋ねる位置を作れなかった型名は綴りのまま残る。綴りのまま比べると、
    /// **別々のファイルが同じ綴りで宣言した構造の違う型が単一化可能に出る**（偽陽性）。
    ///
    /// **[`TypeSignatureOutcome::UnopenedTypeName`] と混ぜない。** あちらは
    /// 尋ねた結果辿れなかったもので、**利用者が次にすることが違う**
    /// （`rules/naming.md`「`untraced type name` と `unopened` を混ぜない」）。
    ///
    /// **束縛された型変数はここに来ない。** 辿る相手が居ないので記録が無いのは
    /// 当たり前で、`syntax::type_structure` が型名から外している。
    ///
    /// **Why not（どの型名だったかを持つ）**: このバリアントは
    /// `classification::signal::TypeSignatureMatch` まで運ばれ、あちらは `Copy`。
    /// 綴りを持たせると `Copy` が外れ、判定の側が文字列を持ち回ることになる。
    /// [`UntracedReason`] は値を持たないので `Copy` のまま運べる。
    UntracedTypeName {
        /// 尋ねていない理由。
        reason: UntracedReason,
    },
    /// **比較に残る綴りに、指す先が書かれた場所で決まる綴りが現れた。**
    ///
    /// 値の名前（`typeof localValue`）・オブジェクト型の計算されたキー
    /// （`{ [key]: string }`）・モジュールの指定子（`import("./local").T`）・`this` 型は
    /// **型名のノードにならない**ので、`syntax::type_reference` が集めず `semantics` も
    /// 辿らない。綴りのまま比べると、**別々のファイルの構造の違う `localValue` が
    /// 単一化可能に出る**（偽陽性）。
    ///
    /// **[`TypeSignatureOutcome::UntracedTypeName`] と混ぜない。** あちらは**型名ではある**ので
    /// 注釈を書けば尋ねる位置ができうるが、こちらは**型名にするところから要る**
    /// （`rules/naming.md`「`site-dependent spelling` を `untraced type name` と混ぜない」）。
    ///
    /// **あちらが必ず注釈で直るとは限らない。** [`UntracedReason::NoTracedRecord`] は
    /// **注釈が書かれているのに集め損ねた**形を含む。それでも「型名かどうか」の線は動かない。
    SiteDependentSpelling,
}

/// 比較に残る綴りの型名を尋ねていない理由。
///
/// **言い切れることが違うので分ける。** 片方は注釈が無いことを構文木から確かめてあり、
/// もう片方は**確かめられていない**。1 語で呼ぶと、確かめてある原因まで
/// 「区別できない」という文で覆うことになる
/// (`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」)。
///
/// **[`UnopenedReason`] と混ぜない。** あちらはサーバやファイルの側の理由で、
/// こちらは**対象のコードか dryguard の側**の話
/// (`rules/naming.md`「`untraced type name` と `unopened` を混ぜない」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntracedReason {
    /// そのチャンクが**注釈を省ける位置**（値の型・引数）の注釈を省いていて、
    /// その位置に型名が残る。
    ///
    /// **その位置に注釈が無いことは確かめてある**（`syntax::chunk` の
    /// `AnnotatedPositions`）。書かれていない出現なので、同じ綴りの書かれた出現の記録を
    /// 綴りで引かない (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
    ///
    /// **引数の位置でこれを出すのは、辿った記録がある綴りに限る。** 引数の型は
    /// **チャンクの外に書かれた注釈**から来ることがある（名前付き関数式が代入先の注釈から
    /// 受け取る形）ので、記録が 1 つも無いときは [`UntracedReason::NoTracedRecord`] が先に出る
    /// （`semantics::type_signature` の `single_outcome_of`）。
    OmittedTypeAnnotation,
    /// ソースの引数の数と、hover の綴りの引数の数が揃わない。
    ///
    /// **どの引数が注釈を省いたかを言えない。** 出現ごとの出どころを持てるのは
    /// **添字で対応が取れるあいだだけ**なので、揃わなければ引数の位置すべてを
    /// 省かれた扱いへ倒す（偽陰性側）。
    ///
    /// **[`UntracedReason::OmittedTypeAnnotation`] と混ぜない。** あちらは注釈が
    /// 無いことを確かめてあるので「注釈を書くと辿れる」と出してよいが、こちらは
    /// **もう書いてあるかもしれない**（`rules/naming.md`「`untraced type name` の
    /// 4 通りを混ぜない」）。
    UnalignedParameters,
    /// 比較に残る綴りの型名に、辿った記録が 2 つ以上当たる（Java だけ）。
    ///
    /// jdtls のメソッドの hover は、修飾名で書いた型も単純名で綴る（`java.sql.Date` も `Date`）。
    /// 単純名で書いた `Date` と修飾名で書いた `java.sql.Date` が並ぶと、`Date` の出現が
    /// どちらを指すかを言えない。
    ///
    /// **[`UntracedReason::NoTracedRecord`] と混ぜない。** 型名は書かれていて、記録もある。
    /// 「書かれていないか、集め損ねた」と出すと、利用者に別の直し先を案内する。
    AmbiguousSimpleName,
    /// 比較に残る綴りの型名に、辿った記録が 1 つも無い。
    ///
    /// **ソースに書かれていないのか、`syntax::type_reference` が集め損ねたのかを
    /// 区別できない。** 集める場所の一覧は TypeScript の文法が持つ形の数だけ増え続けるので、
    /// 「書かれていない」と言い切ると**注釈を書いてある利用者へ嘘の案内を出す**
    /// （名前付き関数式が代入先の注釈から引数の型を受け取る形が実例）。
    ///
    /// **倒れる向きは偽陰性のまま。** 集め損ねても綴りのまま比べに行かないので、
    /// 変わるのは出方だけ（`rules/coding.md`「列挙で判定を組むときは、
    /// 漏れの倒れる向きを選ぶ」）。
    NoTracedRecord,
}

/// その名前が持つ型シグネチャを揃えて、正規化した形にする。
///
/// `document` は先に [`Session::open_document`] で開かせておく。`position` は
/// `Chunk::name_position` が指す識別子の位置、`annotated` は
/// `Chunk::annotated_positions` が答える**注釈を省ける位置**それぞれの注釈の有無、
/// `overloads` は `Chunk::overload_declarations` が返すオーバーロード宣言（名前の位置と、
/// **その宣言の**注釈の有無）。`traced` は `semantics::resolved_type` が型名を宣言まで
/// 辿った結果。
///
/// **`annotated` が使われるのはオーバーロードされていないときだけ。** 宣言が並ぶときは
/// hover を宣言 1 つずつに向けるので、注釈の有無も `overloads` が持つ側を見る。
///
/// **注釈が省かれていれば、その位置に出た型名は辿った記録を綴りで引かない**
/// （[`TypeSignatureOutcome::UntracedTypeName`] になる）。書かれていない出現が、
/// 同じ綴りの書かれた出現の記録に乗るのを防ぐため
/// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
///
/// **オーバーロードされていれば、宣言 1 つずつに尋ねる。** 実装の位置を指した hover は
/// 1 本目しか返さず、残りは件数の要約になる（typescript-language-server 6.0.0 で実測）。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
/// **答えが無い / 読めないは `Err` にしない**（会話は成立しているので、
/// シグナルが取れなかっただけ）。
pub fn type_signature_outcome_of(
    session: &mut Session,
    document: &SourceDocument,
    position: SourcePosition,
    annotated: &AnnotatedPositions,
    overloads: &[OverloadDeclaration],
    traced: &TracedTypeNames,
) -> Result<TypeSignatureOutcome, ClientError> {
    let signature_text = match asked_signature_text_of(session, document, position)? {
        Ok(signature_text) => signature_text,
        Err(outcome) => return Ok(outcome),
    };

    let counted = CountedSignature::from_spelling(signature_text.as_str());
    let not_overloaded = counted.overloads == ALONE && overloads.is_empty();
    if not_overloaded {
        return Ok(single_outcome_of(counted.spelling, annotated, traced));
    }

    if counted.overloads.get() != overloads.len() {
        return Ok(TypeSignatureOutcome::OverloadSetMiscounted {
            counted: counted.overloads,
            found: overloads.len(),
        });
    }

    overload_set_outcome_of(session, document, overloads, counted.overloads, traced)
}

/// オーバーロード宣言 1 つずつに尋ねて、呼べる型シグネチャの集合にする。
///
/// **値の型の注釈は宣言ごとに見る。** 戻り値の注釈を省いた宣言と書いた宣言が並びうるので、
/// 1 つにまとめると**書いた側の注釈で省いた側を測れたことにする**
/// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
///
/// **1 本でも揃わなければ、その 1 本を測れなかった理由をそのまま返す。** 集合として
/// 比べる相手が欠けたまま比べると、確かめられなかったことを答えとして出すことになる
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
///
/// # Errors
///
/// 往復が失敗したとき。
fn overload_set_outcome_of(
    session: &mut Session,
    document: &SourceDocument,
    overloads: &[OverloadDeclaration],
    counted: NonZeroUsize,
    traced: &TracedTypeNames,
) -> Result<TypeSignatureOutcome, ClientError> {
    let mut signatures = Vec::with_capacity(overloads.len());

    for overload in overloads {
        let signature_text =
            match asked_signature_text_of(session, document, overload.name_position())? {
                Ok(signature_text) => signature_text,
                Err(outcome) => return Ok(outcome),
            };

        // 宣言の位置を指した hover にも件数の要約が付く。剥がさないと戻り値の型として読めない
        let declared = CountedSignature::from_spelling(signature_text.as_str());
        match single_outcome_of(declared.spelling, overload.annotated_positions(), traced) {
            TypeSignatureOutcome::Normalized(normalized) => {
                signatures.extend(normalized.into_signatures());
            }
            unavailable @ (TypeSignatureOutcome::OverloadSetMiscounted { .. }
            | TypeSignatureOutcome::NoTypeThere
            | TypeSignatureOutcome::UnreadableHover
            | TypeSignatureOutcome::ServerStillWorking
            | TypeSignatureOutcome::UnreadableSignature
            | TypeSignatureOutcome::HoverNotProvided
            | TypeSignatureOutcome::NoSignatureReader
            | TypeSignatureOutcome::UnopenedTypeName { .. }
            | TypeSignatureOutcome::UntracedTypeName { .. }
            | TypeSignatureOutcome::SiteDependentSpelling) => return Ok(unavailable),
        }
    }

    // 空の集合は作れない（[`OverloadSet::new`]）。揃った本数が 0 なのは、
    // サーバが数えた本数との食い違いそのもの
    let Some(overloads) = OverloadSet::new(signatures) else {
        return Ok(TypeSignatureOutcome::OverloadSetMiscounted { counted, found: 0 });
    };

    Ok(TypeSignatureOutcome::Normalized(overloads))
}

/// Rust の関数の型シグネチャを尋ね、書かれた型名を宣言まで辿って、正規化した形にする。
///
/// `document` は先に [`Session::open_document`] で開かせておく。`position` は
/// `Chunk::name_position` が指す識別子の位置、`type_references` は
/// `Chunk::type_references` が集めた型名。`impl_header` は `Chunk::rust_impl_header`。
/// `cache` は同じセッションで尋ねるチャンクのあいだで共有する宣言側の答え
/// （[`RustDeclarationCache`]）。
///
/// **注釈の有無もオーバーロードも見ない。** Rust の関数は引数と戻り値の型を省けず
/// （省いた戻り値は `()`）、同じ名前で複数のシグネチャを持てない。
///
/// **hover を先に尋ねる。** hover は rust-analyzer の読み込みが落ち着くまで尋ね直すが
/// （`lsp::Connection::hover`）、definition は待たない。読み込み前の definition は
/// **自前の型にも空を返す**ので、先に送るとすべての型名が「宣言の場所を答えない」に
/// 倒れる（rust-analyzer 1.94.1 で実測）。hover が落ちたら definition は送らない。
///
/// **Why not（definition も尋ね直す）**: 落ち着かなかったことを表す答えと、その理由を
/// 開けなかった理由の語彙へ足すことになる。hover の後に送れば同じ落ち着いた状態を尋ねる。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
/// **答えが無い / 読めないは `Err` にしない**（[`type_signature_outcome_of`] と同じ）。
pub fn rust_type_signature_outcome_of(
    session: &mut Session,
    document: &SourceDocument,
    position: SourcePosition,
    type_references: &[TypeReference],
    impl_header: Option<&str>,
    cache: &mut RustDeclarationCache,
) -> Result<TypeSignatureOutcome, ClientError> {
    let signature_text = match asked_signature_text_of(session, document, position)? {
        Ok(signature_text) => signature_text,
        Err(outcome) => return Ok(outcome),
    };

    let traced = rust_traced_type_names_of(session, document, type_references, cache)?;
    let signature_text = match super::resolved_type::restored_array_spelling_of(
        session,
        cache,
        document,
        position,
        &signature_text,
        impl_header,
    )? {
        Ok(signature) => signature,
        Err(reason) => return Ok(TypeSignatureOutcome::UnopenedTypeName { reason }),
    };
    Ok(rust_normalized_in_impl(
        &signature_text,
        &traced,
        impl_header,
    ))
}

/// Swift の関数・`init`・`deinit` の型シグネチャを尋ね、書かれた型名を宣言まで辿って、
/// 正規化した形にする。
///
/// `document` は先に [`Session::open_document`] で開かせておく。`position` は
/// `Chunk::name_position`、`type_references` は `Chunk::type_references`、`enclosing_type` は
/// `Chunk::swift_enclosing_type`。`cache` は型名の使用位置への definition / hover の答えと、
/// `typealias` を開いた答えを候補チャンクのあいだで共有する（[`SwiftDeclarationCache`]）。
///
/// **注釈の有無もオーバーロードも見ない。** Swift の引数は型を省けず、省いた戻り値は推論ではなく
/// `()` に決まる（`syntax::chunk` の `swift_annotated_positions_of`）。同じ名前の関数は
/// ラベルか型で別の宣言になり、hover は宣言 1 つを綴る。
///
/// **hover を先に尋ねる**（Rust と同じ順）。sourcekit-lsp は握手の後に index を待つので
/// （`lsp` の `index synchronization`）、順で答えが変わることは実測していないが、hover が
/// 落ちたら definition を送らずに済む。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
/// **答えが無い / 読めないは `Err` にしない**（[`type_signature_outcome_of`] と同じ）。
pub(crate) fn swift_type_signature_outcome_of(
    session: &mut Session,
    cache: &mut SwiftDeclarationCache,
    document: &SourceDocument,
    position: SourcePosition,
    type_references: &[TypeReference],
    enclosing_type: Option<&SwiftEnclosingType>,
) -> Result<TypeSignatureOutcome, ClientError> {
    let signature_text = match asked_signature_text_of(session, document, position)? {
        Ok(signature_text) => signature_text,
        Err(outcome) => return Ok(outcome),
    };

    let traced = swift_traced_type_names_of(session, cache, document, type_references)?;
    Ok(swift_normalized_outcome_of(
        &signature_text,
        &traced,
        enclosing_type,
    ))
}

/// sourcekit-lsp が返した綴り 1 本を、1 本だけの集合へ正規化した結果。
///
/// **答えの並びは Rust と同じ**（[`rust_normalized_outcome_of`]）。開けなかった型名 →
/// `Self` → 辿った記録の無い型名の順に見て、どれにも当たらなければ比べられる形にする。
///
/// **辿った型名は宣言の場所で比べる**（`semantics::resolved_type` の
/// `SwiftDeclarationCache::declared_resolution_of`）。開いた `typealias` は右辺に置き換える。省略形の名前が
/// 標準ライブラリを指すかも辿った宣言の場所で決める。辿れなかった名前は利用者の型として
/// 型名に残り、下の順で測れない側へ倒れる。
pub(crate) fn swift_normalized_outcome_of(
    signature_text: &SignatureText,
    traced: &TracedTypeNames,
    enclosing_type: Option<&SwiftEnclosingType>,
) -> TypeSignatureOutcome {
    let resolve = |name: &str| traced.resolved().swift_type_of(name).cloned();
    let Some(callable) =
        SwiftCallable::from_spelling(signature_text.as_str(), &resolve, enclosing_type)
    else {
        return TypeSignatureOutcome::UnreadableSignature;
    };

    let type_names = callable.type_names();
    if let Some(reason) = type_names
        .iter()
        .find_map(|name| traced.unopened_reason_of(name))
    {
        return TypeSignatureOutcome::UnopenedTypeName { reason };
    }
    if let Some(failure) = callable.type_failure() {
        return TypeSignatureOutcome::UnopenedTypeName {
            reason: swift_type_reason_of(failure),
        };
    }

    // `Self` は囲む型で決まるが、プロトコルの拡張では採用する型ごとに違う
    if callable.refers_to_self() {
        return TypeSignatureOutcome::SiteDependentSpelling;
    }

    if type_names.iter().any(|name| !is_traced(name, traced)) {
        return TypeSignatureOutcome::UntracedTypeName {
            reason: UntracedReason::NoTracedRecord,
        };
    }

    // 宣言の場所は型名の位置に置いてある（`SwiftDeclarationCache::declared_resolution_of`）。名前で引く一覧を
    // 重ねると、`typealias` の名前と右辺の型名の宣言が食い違い、同じ型が重ならない
    TypeSignatureOutcome::Normalized(OverloadSet::of_one(TypeSignature {
        chunk_type: ComparedChunkType::Swift(callable),
        declarations: Vec::new(),
        qualified_types: Vec::new(),
    }))
}

/// Java のメソッド・コンストラクタの型シグネチャを尋ね、書かれた型名を宣言まで辿って、
/// 正規化した形にする。
///
/// `document` は先に [`Session::open_document`] で開かせておく。`position` は
/// `Chunk::name_position`、`type_references` は `Chunk::type_references`、`enclosing_type` は
/// `Chunk::java_enclosing_type`。
///
/// **注釈の有無もオーバーロードも見ない。** Java の引数と戻り値は型を省けず
/// （`syntax::chunk` は `AnnotatedPositions::AllWritten`）、同じ名前のメソッドは引数の型で
/// 別の宣言になり、hover は名前の位置の宣言 1 つを綴る。
///
/// **hover を先に尋ねる**（Rust・Swift と同じ順）。hover が落ちたら definition を送らずに済む。
/// 囲む型を名前で言えないメンバーは、hover も送らずに [`TypeSignatureOutcome::NoSignatureReader`]
/// を返す（レシーバを綴れないので、綴りが返っても読めない）。
///
/// # Errors
///
/// そのドキュメントを開かせていないとき、往復が失敗したとき。
/// **答えが無い / 読めないは `Err` にしない**（[`type_signature_outcome_of`] と同じ）。
pub(crate) fn java_type_signature_outcome_of(
    session: &mut Session,
    document: &SourceDocument,
    position: SourcePosition,
    type_references: &[TypeReference],
    enclosing_type: Option<&JavaEnclosingType>,
) -> Result<TypeSignatureOutcome, ClientError> {
    if enclosing_type.is_none() {
        return Ok(TypeSignatureOutcome::NoSignatureReader);
    }
    let signature_text = match asked_signature_text_of(session, document, position)? {
        Ok(signature_text) => signature_text,
        Err(outcome) => return Ok(outcome),
    };

    let traced = java_traced_type_names_of(session, document, type_references)?;
    Ok(java_normalized_outcome_of(
        &signature_text,
        &traced,
        enclosing_type,
    ))
}

/// jdtls が返した綴り 1 本を、1 本だけの集合へ正規化した結果。
///
/// **答えの並びは Swift と同じ**（[`swift_normalized_outcome_of`]）から `Self` を除いたもの。
/// 開けなかった型名 → 辿った記録の無い型名 → 記録が 2 つ以上当たる型名の順に見て
/// （[`java_records_of`]）、どれにも当たらなければ比べられる形にする。
/// Java の綴りに、書かれた場所で指す先が変わる型（Swift の `Self`）は無い。
///
/// 囲む型を名前で言えないメンバー（`enclosing_type` が `None`）は
/// [`TypeSignatureOutcome::NoSignatureReader`]。
pub(crate) fn java_normalized_outcome_of(
    signature_text: &SignatureText,
    traced: &TracedTypeNames,
    enclosing_type: Option<&JavaEnclosingType>,
) -> TypeSignatureOutcome {
    let Some(enclosing_type) = enclosing_type else {
        return TypeSignatureOutcome::NoSignatureReader;
    };
    let Some(callable) = JavaCallable::from_spelling(signature_text.as_str(), enclosing_type)
    else {
        return TypeSignatureOutcome::UnreadableSignature;
    };

    let records = match java_records_of(callable.type_names(), traced) {
        Ok(records) => records,
        Err(outcome) => return outcome,
    };
    TypeSignatureOutcome::Normalized(OverloadSet::of_one(TypeSignature {
        chunk_type: ComparedChunkType::Java(callable),
        declarations: records.declarations,
        qualified_types: records.qualified_types,
    }))
}

/// Java の比較に残る型名それぞれに当たった記録。どちらも名前順で、名前は hover の綴りに残った名前。
struct JavaRecords {
    declarations: Vec<TypeDeclaration>,
    qualified_types: Vec<QualifiedTypeName>,
}

/// Java の比較に残る型名 1 つに当たった、辿った記録 1 つ。
enum JavaRecord<'traced> {
    Declared(&'traced TypeDeclaration),
    Qualified(&'traced QualifiedTypeName),
    Unopened(UnopenedReason),
}

impl JavaRecord<'_> {
    /// 2 つの記録が同じ型を指すと確かめられるか。宣言の場所か完全修飾名が等しいときだけ。
    ///
    /// **開けなかった記録はどれとも同じと言わない。** 何を指すかを確かめていない。
    fn is_same_type_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Declared(a), Self::Declared(b)) => a.site() == b.site(),
            (Self::Qualified(a), Self::Qualified(b)) => a.qualified_name() == b.qualified_name(),
            (Self::Declared(_) | Self::Qualified(_) | Self::Unopened(_), _) => false,
        }
    }
}

/// 比較に残る型名（hover の綴り）それぞれに、辿った記録（ソースに書いた綴り）を当てる。
///
/// **区切りの並びの末尾で当てる。** jdtls 1.63.0 のメソッドの hover は、修飾名で書いた型も
/// 単純名で綴る（`java.sql.Date d` も `Date d`。#517 で実測）。完全一致で引くと、修飾名で
/// 書いた型（`java.util.List` / `Outer.Inner`）がいつも「尋ねていない」に落ちる。
/// **当たる記録がすべて同じ型を指すときだけ使う。** 違う型の記録が 2 つ以上なら、その名前の
/// 出現がどれを指すかを言えない（単純名で書いた `Date` と修飾名で書いた `java.sql.Date`）。
/// 同じ型を `List` と `java.util.List` で書き分けたのは、どちらを当てても同じ答え。
///
/// 答えの並びは、開けなかった型名 → 記録の無い型名 → 違う型の記録が 2 つ以上当たる型名。
///
/// # Errors
///
/// 当たった記録が開けなかった型名なら [`TypeSignatureOutcome::UnopenedTypeName`]、
/// 当たる記録が無い・違う型の記録が 2 つ以上なら [`TypeSignatureOutcome::UntracedTypeName`]。
fn java_records_of(
    type_names: &BTreeSet<String>,
    traced: &TracedTypeNames,
) -> Result<JavaRecords, TypeSignatureOutcome> {
    let mut matched = Vec::new();
    let mut unrecorded = false;
    let mut ambiguous = false;
    for name in type_names {
        let declared = traced
            .declared()
            .iter()
            .filter(|record| ends_with_segments(record.name(), name))
            .map(JavaRecord::Declared);
        let qualified = traced
            .qualified()
            .iter()
            .filter(|record| ends_with_segments(record.name(), name))
            .map(JavaRecord::Qualified);
        let unopened = traced
            .unopened()
            .iter()
            .filter(|record| ends_with_segments(record.name(), name))
            .map(|record| JavaRecord::Unopened(record.reason()));
        let mut records = declared.chain(qualified).chain(unopened);
        let Some(first) = records.next() else {
            unrecorded = true;
            continue;
        };
        if records.all(|record| record.is_same_type_as(&first)) {
            matched.push((name, first));
        } else {
            ambiguous = true;
        }
    }

    if let Some(reason) = matched.iter().find_map(|(_, record)| match record {
        JavaRecord::Unopened(reason) => Some(*reason),
        JavaRecord::Declared(_) | JavaRecord::Qualified(_) => None,
    }) {
        return Err(TypeSignatureOutcome::UnopenedTypeName { reason });
    }
    if unrecorded {
        return Err(TypeSignatureOutcome::UntracedTypeName {
            reason: UntracedReason::NoTracedRecord,
        });
    }
    if ambiguous {
        return Err(TypeSignatureOutcome::UntracedTypeName {
            reason: UntracedReason::AmbiguousSimpleName,
        });
    }

    let mut records = JavaRecords {
        declarations: Vec::new(),
        qualified_types: Vec::new(),
    };
    for (name, record) in matched {
        match record {
            JavaRecord::Declared(declaration) => records.declarations.push(TypeDeclaration::new(
                name.clone(),
                declaration.site().clone(),
            )),
            JavaRecord::Qualified(qualified) => records.qualified_types.push(
                QualifiedTypeName::new(name.clone(), qualified.qualified_name().clone()),
            ),
            JavaRecord::Unopened(_) => {}
        }
    }
    Ok(records)
}

/// rust-analyzer が返した関数の綴り 1 本を、1 本だけの集合へ正規化した結果。
///
/// **答えの並びは TypeScript と同じ**（`single_outcome_of`）。開けなかった型名 →
/// 書かれた場所で決まる綴り → 辿った記録の無い型名の順に見て、どれにも当たらなければ
/// 比べられる形にする。
///
/// **右辺は型名の位置だけに差し込む。** 宣言側で解決・正規化した綴りを
/// `syntax::rust_callable` がそのまま使い、使用側の型変数や宣言記録を流用しない。
pub fn rust_normalized_outcome_of(
    signature_text: &SignatureText,
    traced: &TracedTypeNames,
) -> TypeSignatureOutcome {
    rust_normalized_in_impl(signature_text, traced, None)
}

fn rust_normalized_in_impl(
    signature_text: &SignatureText,
    traced: &TracedTypeNames,
    impl_header: Option<&str>,
) -> TypeSignatureOutcome {
    let Some(callable) = RustCallable::from_spelling(
        signature_text.as_str(),
        &|name| traced.resolved().rust_type_of(name),
        impl_header,
    ) else {
        return TypeSignatureOutcome::UnreadableSignature;
    };

    if callable.has_unopenable_associated_type() {
        return TypeSignatureOutcome::UnopenedTypeName {
            reason: UnopenedReason::UnopenableAssociatedType,
        };
    }
    if callable.has_unopenable_alias() {
        return TypeSignatureOutcome::UnopenedTypeName {
            reason: UnopenedReason::UnopenableAlias,
        };
    }

    let type_names = callable.type_names();
    if let Some(reason) = type_names
        .iter()
        .find_map(|name| traced.unopened_reason_of(name))
    {
        return TypeSignatureOutcome::UnopenedTypeName { reason };
    }

    // 囲む impl が無い Self と、まだ解決していない関連型は綴りだけで比べない
    if callable.refers_to_self() {
        return TypeSignatureOutcome::SiteDependentSpelling;
    }

    // **トレイトの名前も数える。** 別々のモジュールが同じ名前のトレイトを宣言していると、
    // 綴りのまま比べた境界は要求の違う 2 つを単一化可能と答える
    if type_names.iter().any(|name| !is_traced(name, traced)) {
        return TypeSignatureOutcome::UntracedTypeName {
            reason: UntracedReason::NoTracedRecord,
        };
    }

    let declarations = declarations_named_in(type_names, traced.declared());
    TypeSignatureOutcome::Normalized(OverloadSet::of_one(TypeSignature {
        chunk_type: ComparedChunkType::Rust(callable),
        declarations,
        qualified_types: Vec::new(),
    }))
}

/// その位置にある名前の型の綴り。答えが返らなければ、その理由の答え。
///
/// **綴りが返ったかどうかで分けるだけ。** 正規化はここではしない。
///
/// # Errors
///
/// 往復が失敗したとき。
fn asked_signature_text_of(
    session: &mut Session,
    document: &SourceDocument,
    position: SourcePosition,
) -> Result<Result<SignatureText, TypeSignatureOutcome>, ClientError> {
    let asked = match session.hover(document, position)? {
        HoverOutcome::Answered(signature_text) => Ok(signature_text),
        HoverOutcome::NoAnswer => Err(TypeSignatureOutcome::NoTypeThere),
        HoverOutcome::Unreadable => Err(TypeSignatureOutcome::UnreadableHover),
        HoverOutcome::ServerStillWorking => Err(TypeSignatureOutcome::ServerStillWorking),
        HoverOutcome::NotSupported => Err(TypeSignatureOutcome::HoverNotProvided),
    };

    Ok(asked)
}

/// 綴り 1 本を正規化した結果。読み解けなかった / 開けなかった型名が残ったなら、その旨。
///
/// **綴りが自分で「他にもある」と言っていれば、集合を揃えられない。** 尋ねる先が
/// 1 つしか無いので、隠れているオーバーロードを取りに行けない。
pub fn normalized_outcome_of(
    signature_text: &SignatureText,
    annotated: &AnnotatedPositions,
    traced: &TracedTypeNames,
) -> TypeSignatureOutcome {
    let counted = CountedSignature::from_spelling(signature_text.as_str());
    if counted.overloads != ALONE {
        return TypeSignatureOutcome::OverloadSetMiscounted {
            counted: counted.overloads,
            found: 1,
        };
    }

    single_outcome_of(counted.spelling, annotated, traced)
}

/// 件数の要約を剥がした綴り 1 本を、1 本だけの集合へ正規化した結果。
///
/// **開けなかった型名を見るのは、正規化した後の綴りに対してだけ**
/// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
/// 差し込みで消えた型名も、正規化で落ちる関数の名前も、比較には残らないので
/// 答えを変えない。
fn single_outcome_of(
    spelling: &str,
    annotated: &AnnotatedPositions,
    traced: &TracedTypeNames,
) -> TypeSignatureOutcome {
    let Some(normalized) = NormalizedSignature::from_spelling(spelling, traced) else {
        return unreadable_outcome_of(spelling, traced);
    };

    // **「尋ねていない」より先に見る。** どちらも「測れない」だが、開けなかった理由のほうが
    // 利用者の次の手（サーバを替える / ファイルを読めるようにする）に直結する。
    // 名前順で先に来るものを出す。尋ねた順に任せると、同じ綴りが巡ごとに違う理由を出す
    let unopened = normalized
        .remaining_type_names
        .iter()
        .find_map(|name| traced.unopened_reason_of(name));

    if let Some(reason) = unopened {
        return TypeSignatureOutcome::UnopenedTypeName { reason };
    }

    // **「尋ねていない」より先に見る。** こちらは**型に名前を付けるところから要る**ので、
    // 注釈を書けば位置ができうる側より手数が多い。手数の多いほうを先に出さないと、
    // 注釈を書いた利用者が同じ「測れない」で戻ってくる。
    // **「尋ねていない」側が必ず注釈で直るわけではない**（`UntracedReason::NoTracedRecord`）が、
    // 型名ですらないこちらは**どう書いても位置ができない**ので、並びは変わらない
    if !normalized.names_only_types {
        return TypeSignatureOutcome::SiteDependentSpelling;
    }

    // **注釈を省いた位置の型名は、綴りで引かずに「尋ねていない」へ倒す。** 同じ綴りが
    // 書かれた位置にもあると `is_traced` は `true` を返すが、それは**別の出現**を
    // 尋ねた記録でしかない（`rules/architecture.md`「どこまでを「取れなかった」に数えるか」）
    //
    // **値の型だけは、記録が無い側より先に出す。** 注釈が無いことを構文木から確かめて
    // あるので直す先を言い切ってよく、後ろに置くと**確かめてある原因を
    // 「区別できない」という文で覆う**ことになる
    if omitted_value_type_holds_a_name(&normalized, annotated) {
        return TypeSignatureOutcome::UntracedTypeName {
            reason: UntracedReason::OmittedTypeAnnotation,
        };
    }

    // **記録が無いことしか言えない。** 書かれていないのか `syntax::type_reference` が
    // 集め損ねたのかはここからは分からないので、理由を分けて出方に残す
    let no_traced_record = normalized
        .traceable_type_names
        .iter()
        .any(|name| !is_traced(name, traced));

    if no_traced_record {
        return TypeSignatureOutcome::UntracedTypeName {
            reason: UntracedReason::NoTracedRecord,
        };
    }

    // **引数は記録が無い側より後ろに置く。** 引数の型は**チャンクの外に書かれた注釈から
    // 来ることがある**（名前付き関数式が代入先の注釈から受け取る形）ので、引数リストに
    // 注釈が無いことは**ソースのどこにも書かれていないことを意味しない**。記録が 1 つも
    // 無いときに「注釈を書くと辿れる」と出すと、**注釈を書いてある利用者に嘘の案内**になる。
    // 値の型にこの抜け道が無いのは、外側の注釈が綴り全体を決める形を
    // `syntax::chunk` の `AnnotatedPositions::AllWritten` が先に畳むため
    if let Some(reason) = omitted_parameter_reason_of(&normalized, annotated) {
        return TypeSignatureOutcome::UntracedTypeName { reason };
    }

    TypeSignatureOutcome::Normalized(OverloadSet::of_one(normalized.signature))
}

/// 値の型の注釈が省かれていて、その位置に辿る相手になる型名が残っているか。
///
/// `normalized` は正規化した結果、`annotated` はそのチャンクの宣言が
/// **注釈を省ける位置**それぞれに注釈を書いたか。
///
/// **差し込む前の綴りを読めなかったときは、型名が在ったかもしれないほうへ倒す。**
fn omitted_value_type_holds_a_name(
    normalized: &NormalizedSignature,
    annotated: &AnnotatedPositions,
) -> bool {
    let AnnotatedPositions::Declared { value_type, .. } = annotated else {
        // 外側の型が綴り全体を決める形。どの位置にも推論された型名は現れない
        return false;
    };

    let holds_a_name = normalized
        .spelled_positions
        .as_ref()
        .is_none_or(|spelled| !spelled.value_type.is_empty());

    *value_type == TypeAnnotation::Omitted && holds_a_name
}

/// 注釈を省いた引数に型名が残っているなら、それを「尋ねていない」に数える理由。
/// 残っていなければ `None`。
///
/// `normalized` は正規化した結果、`annotated` はそのチャンクの宣言が
/// **注釈を省ける位置**それぞれに注釈を書いたか。
///
/// **添字で対応が取れるのは、ソースの引数の数と綴りの引数の数が揃ったときだけ。**
/// 揃わなければ引数の位置すべてを省かれた扱いへ倒し、理由を
/// [`UntracedReason::UnalignedParameters`] に分ける（**どの引数が省いたのかを言えない**ので、
/// 「その引数に注釈を書くと辿れる」と言い切れない）。
fn omitted_parameter_reason_of(
    normalized: &NormalizedSignature,
    annotated: &AnnotatedPositions,
) -> Option<UntracedReason> {
    let AnnotatedPositions::Declared { parameters, .. } = annotated else {
        return None;
    };

    // 差し込む前の綴りを読めなかったときは、型名が在ったかもしれないほうへ倒す
    let Some(spelled) = normalized.spelled_positions.as_ref() else {
        let omitted_somewhere = parameters.contains(&TypeAnnotation::Omitted);
        return omitted_somewhere.then_some(UntracedReason::OmittedTypeAnnotation);
    };

    if parameters.len() != spelled.parameters.len() {
        let any_parameter_holds_a_name = spelled.parameters.iter().any(|names| !names.is_empty());
        return any_parameter_holds_a_name.then_some(UntracedReason::UnalignedParameters);
    }

    let inferred_parameter = parameters
        .iter()
        .zip(&spelled.parameters)
        .any(|(annotation, names)| *annotation == TypeAnnotation::Omitted && !names.is_empty());

    inferred_parameter.then_some(UntracedReason::OmittedTypeAnnotation)
}

/// その型名を宣言まで辿ろうとした記録があるか。
///
/// 宣言の場所が取れた・開いた綴りが取れた・開けなかった、の**どれかに入っていれば
/// 尋ねている**。どれにも無ければ `syntax` がその名前を集めておらず、**そもそも
/// 尋ねていない**。
///
/// **集めなかった理由までは言えない。** ソースに書かれていないのか
/// （`syntax::type_reference` は書かれた型名しか集められない）、書かれているのに
/// 集める場所の一覧から漏れたのかは、ここからは区別が付かない
/// （[`UntracedReason::NoTracedRecord`]）。
///
/// **束縛された型変数はここへ来ない。** `syntax::type_structure` が型名から外すので、
/// 比較に残る綴りの型名に現れない。
fn is_traced(name: &str, traced: &TracedTypeNames) -> bool {
    let declared = traced
        .declared()
        .iter()
        .any(|declaration| declaration.name() == name);
    let opened = traced.resolved().resolved_of(name).is_some();
    let unopened = traced.unopened_reason_of(name).is_some();

    declared || opened || unopened
}

/// アクセサが読む側か書く側か。
///
/// **[`ChunkType`] と別に持つ。** あちらは読んだ型を一緒に持つ形で、こちらは
/// **綴りを読む前に接頭辞だけで決まる**（[`ACCESSOR_PREFIXES`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccessorAccess {
    /// 読む側（`(getter)`）。
    Read,
    /// 書く側（`(setter)`）。
    Written,
}

impl AccessorAccess {
    /// メンバーとしての型を、その向きのチャンクの型にする。
    fn chunk_type_of(self, member_type: TypeStructure) -> ChunkType {
        match self {
            Self::Read => ChunkType::Read(member_type),
            Self::Written => ChunkType::Written(member_type),
        }
    }
}

/// アクセサに返った綴りを、メンバーとしての型と、それが言うチャンクの型に割った形。
///
/// hover はアクセサに**プロパティとしての型**を返す（`(getter) C.value: string`）。
/// チャンクのほうはアクセサ関数なので、`get value(): T` の呼べる型は `() => T` と
/// **1 段ずれる**。割った右辺を型 1 つ分として読み、**呼べる型としては読まない**
/// (`rules/naming.md`「`accessor` を、関数を持つプロパティと混ぜない」)。
struct AccessorSpelling<'text> {
    /// メンバーとしての型の綴り（`type spelling`）。
    member_type: &'text str,
    /// その綴りが言っている読み書きの向き。
    access: AccessorAccess,
}

impl<'text> AccessorSpelling<'text> {
    /// 件数の要約を剥がした綴りから割る。アクセサの綴りでなければ `None`。
    ///
    /// **接頭辞を落としてから、深さ 0 の最初の `:` で割る。** メンバーの名前に続く `:` が
    /// 型の手前の区切りで、型の中の `:`（引数リスト・オブジェクト型）は深さで外れる。
    ///
    /// **割る前に接頭辞を見る。** [`SplitSignature`] は型が関数型だと
    /// （`(getter) C.handler: (a: string) => void`）プロパティの型のほうの括弧組を
    /// 引数リストとして掴むので、割った後では手遅れになる。
    fn from_spelling(text: &'text str) -> Option<Self> {
        let text = text.trim_start();
        let (prefix, access) = ACCESSOR_PREFIXES
            .iter()
            .find(|(prefix, _)| text.starts_with(prefix))?;

        let named = text.get(prefix.len()..)?;
        let separator = SignatureScan::new(named).top_level_index_of(':')?;
        let member_type = named.get(separator + ':'.len_utf8()..)?.trim();

        Some(Self {
            member_type,
            access: *access,
        })
    }

    /// メンバーとしての型を開いて読んだ、まだ付け替えていないチャンクの型。
    /// 型として読めない綴りでは `None`。
    fn to_chunk_type(&self, resolved: &ResolvedTypes) -> Option<ChunkType> {
        let opened = opened_spelling_of(self.member_type, resolved)?;

        Some(
            self.access
                .chunk_type_of(TypeStructure::from_spelling(&opened)?),
        )
    }
}

/// 件数の要約を剥がした綴りと、サーバが数えた本数。
///
/// hover はオーバーロードされた関数について 1 本だけを綴り、残りを
/// `(+1 overload)` と要約する（typescript-language-server 6.0.0 で実測）。
/// **要約は綴りの一部だが型ではない**ので、読む前に剥がす。
struct CountedSignature<'text> {
    /// 要約を剥がした綴り。
    spelling: &'text str,
    /// サーバが数えた、その名前で呼べる型シグネチャの本数。要約が無ければ 1。
    ///
    /// **綴られている 1 本を数に含めるので 0 にならない。**
    overloads: NonZeroUsize,
}

impl CountedSignature<'_> {
    /// hover が返した綴りから読む。要約が付いていなければ本数は 1。
    fn from_spelling(text: &str) -> CountedSignature<'_> {
        let alone = CountedSignature {
            spelling: text,
            overloads: ALONE,
        };

        let trimmed = text.trim_end();
        let Some(summarized) = trimmed.strip_suffix(')') else {
            return alone;
        };
        let Some(opened) = summarized.rfind(OVERLOAD_COUNT_PREFIX) else {
            return alone;
        };
        let (Some(summary), Some(spelling)) = (
            summarized.get(opened + OVERLOAD_COUNT_PREFIX.len()..),
            trimmed.get(..opened),
        ) else {
            return alone;
        };
        let Some(hidden) = hidden_overloads_of(summary) else {
            return alone;
        };

        CountedSignature {
            spelling: spelling.trim_end(),
            overloads: ALONE.saturating_add(hidden),
        }
    }
}

/// 要約の中身が数えている、綴られていないオーバーロードの本数。要約でなければ `None`。
///
/// `summary` は `(+` と `)` に挟まれた中身（`1 overload` / `2 overloads`）。
fn hidden_overloads_of(summary: &str) -> Option<usize> {
    let (hidden, unit) = summary.split_once(' ')?;
    if unit.trim_end_matches(PLURAL_SUFFIX) != OVERLOAD_COUNT_UNIT {
        return None;
    }

    hidden.parse().ok()
}

/// 正規化できなかった綴りの答え。開けなかった型名のせいで読めないなら、その理由。
///
/// **シグネチャ全体が 1 つの型名に置き換わっている形（`const halved: Scaling`）は、
/// その型名を開けないと引数リストが現れず割れない。** 読めなかったこととして出すと、
/// **利用者は dryguard 側の穴だと読む**（直す先は「その型名を開けるようにする」なのに）。
///
/// **割れる綴りは見ない。** そこで読めなかった原因は注釈の外（壊れた引数の綴りなど）に
/// あり、注釈に書かれた型名を理由にすると別の原因を答えることになる（[`annotation_of`]）。
fn unreadable_outcome_of(spelling: &str, traced: &TracedTypeNames) -> TypeSignatureOutcome {
    let Some(reason) = unopened_annotation_reason_of(&flattened(spelling), traced) else {
        return TypeSignatureOutcome::UnreadableSignature;
    };

    TypeSignatureOutcome::UnopenedTypeName { reason }
}

/// 注釈に書かれた型名のうち、開けなかったものの理由。開けていれば `None`。
///
/// 名前順で先に来るものを出す（[`single_outcome_of`] と同じ理由）。
fn unopened_annotation_reason_of(text: &str, traced: &TracedTypeNames) -> Option<UnopenedReason> {
    let (_, annotated) = annotation_of(text)?;

    declared_type_names_of(annotated)?
        .iter()
        .find_map(|name| traced.unopened_reason_of(name))
}

/// 1 つの名前が持つ型シグネチャの並び。オーバーロードされていなければ 1 本
/// （アクセサはオーバーロードできないので常に 1 本）。
///
/// **比較の単位はこちら**（[`TypeSignature`] ではない）。hover が綴るのは 1 本だけなので、
/// 1 本だけを比べると**隠れているオーバーロードが違う 2 つを単一化可能と答える**。
///
/// **並びをそのまま持つ。** TypeScript のオーバーロード解決は書かれた順に突き合わせて
/// 最初に合ったものを採るので、並べ替えると**同じ呼び出しが別のシグネチャに解決する**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadSet {
    signatures: Vec<TypeSignature>,
}

impl OverloadSet {
    /// 宣言に書かれた順の型シグネチャから組み立てる。1 本も無ければ `None`。
    ///
    /// **空の集合を作れないようにする**（`rules/coding.md`「生成時に検証し、
    /// 不正な値を存在させない」）。通すと後段が「呼べる形が無い型」と読むが、
    /// 実際には**1 本も揃えられなかった**。
    fn new(signatures: Vec<TypeSignature>) -> Option<Self> {
        if signatures.is_empty() {
            return None;
        }

        Some(Self { signatures })
    }

    /// オーバーロードされていない関数の集合。
    fn of_one(signature: TypeSignature) -> Self {
        Self {
            signatures: vec![signature],
        }
    }

    /// 2 つの集合が同じ型構造に重なるか。
    ///
    /// 本数・並び・1 本ずつの形のどれかが違えば重ならない。引数名と型変数名の違いは
    /// 正規化の時点で消えている（[`TypeSignature`]）。
    pub fn is_unifiable_with(&self, other: &Self) -> bool {
        self == other
    }

    /// 並びをそのまま取り出す。集合を組み立て直す側が使う。
    fn into_signatures(self) -> Vec<TypeSignature> {
        self.signatures
    }
}

/// そのチャンクが外から使われる形。
///
/// **アクセサに呼べる型を持たせない。** hover が返すのはメンバーとしての型で、
/// `get value(): T` の呼べる型（`() => T`）は**どこにも書かれていない**。
/// 合成すると、実在しない型を比較の材料にすることになる
/// (`rules/coding.md`「不正な状態を型で表現できなくする」)。
///
/// **読む側と書く側を分ける。** `o.value` と `o.value = x` は差し替えられないので、
/// 同じ型でも共通化の候補としては重ならない。畳むと**同じ型の getter と setter が
/// 単一化可能に出る**（偽陽性）ので、漏れが偽陰性へ倒れる側へ寄せる
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
///
/// **Why not（向きを印として [`TypeSignature`] の側に持つ）**: アクセサが呼べる型を
/// 持っているという嘘が型の中に残る。印を読み落とした比較が書けてしまうので、
/// 持てる形のほうを分ける。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChunkType {
    /// 呼ぶ / `new` する（`f(a)` / `new C(a)`）。
    Callable(Callable),
    /// 読む（`get value(): T` の `T`）。
    Read(TypeStructure),
    /// 書く（`set value(next: T)` の `T`）。
    Written(TypeStructure),
}

impl ChunkType {
    /// 型変数を出現順に付け替え、可換な並びを固定した形。
    /// 綴りのまま持っている部分を読めなければ `None`。
    fn normalized(self) -> Option<Self> {
        Some(match self {
            Self::Callable(callable) => Self::Callable(callable.normalized()?),
            Self::Read(member_type) => Self::Read(member_type.normalized()?),
            Self::Written(member_type) => Self::Written(member_type.normalized()?),
        })
    }

    /// 綴りに残っている型名。綴りのまま持っている部分を読めなければ `None`。
    fn traceable_type_names(&self) -> Option<BTreeSet<String>> {
        match self {
            Self::Callable(callable) => callable.traceable_type_names(),
            Self::Read(member_type) | Self::Written(member_type) => {
                member_type.traceable_type_names()
            }
        }
    }

    fn type_names(&self) -> Option<BTreeSet<String>> {
        match self {
            Self::Callable(callable) => callable.type_names(),
            Self::Read(member_type) | Self::Written(member_type) => member_type.type_names(),
        }
    }

    /// **値の型の位置**に残っている型名のうち、宣言を辿る相手になりうるもの。
    /// 綴りのまま持っている部分を読めなければ `None`。
    ///
    /// **アクセサはメンバーとしての型がまるごと値の型。** 読む側は `get value(): T` の `T`、
    /// 書く側は `set value(next: T)` の `T` で、どちらも hover が綴るのはその 1 つだけ
    /// （`rules/naming.md`「`accessor` を、関数を持つプロパティと混ぜない」）。
    fn value_type_names(&self) -> Option<BTreeSet<String>> {
        match self {
            Self::Callable(callable) => callable.value_type_names(),
            Self::Read(member_type) | Self::Written(member_type) => {
                member_type.traceable_type_names()
            }
        }
    }

    /// **引数の位置**ごとに残っている型名のうち、宣言を辿る相手になりうるもの。
    /// 綴りに並んだ順。綴りのまま持っている部分を読めなければ `None`。
    ///
    /// **アクセサの綴りは引数リストを持たない**（`(setter) Holder.value: T`）。
    /// 書ける型が受け取る型はメンバーの型そのもので、値の型の側が答える
    /// （`rules/naming.md`「`value type` を「戻り値の型」と呼ばない」）。
    fn parameter_type_names(&self) -> Option<Vec<BTreeSet<String>>> {
        match self {
            Self::Callable(callable) => callable.parameter_type_names(),
            Self::Read(_) | Self::Written(_) => Some(Vec::new()),
        }
    }

    /// 比較に残る綴りが、型の名前だけで書かれているか。
    /// 綴りのまま持っている部分を読めなければ `None`。
    fn names_only_types(&self) -> Option<bool> {
        match self {
            Self::Callable(callable) => callable.names_only_types(),
            Self::Read(member_type) | Self::Written(member_type) => member_type.names_only_types(),
        }
    }
}

/// 単一化の可否を比べられる形に直した型シグネチャ 1 本。
///
/// 引数名を落とし、型変数を出現順に付け替えてある。**比べる相手は
/// [`OverloadSet`]** で、この 1 本だけを外から比べることはない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeSignature {
    /// そのチャンクが外から使われる形。
    ///
    /// **綴りではなく構造で持つ。** 同じ型に 2 通り以上の綴りがある
    /// （共用体の並び・冗長な括弧・タプルのラベル）ので、綴りの一致で比べると
    /// **書かれ方の違いが型の違いに見える**（`syntax::type_structure`）。
    chunk_type: ComparedChunkType,
    /// 綴りに残った型名が、それぞれどこで宣言されているか。**名前順**。
    /// **Swift では空。** 宣言の場所は型名の位置に置いてある（`SwiftDeclarationCache::declared_resolution_of`）。
    ///
    /// **綴りは書いた人の位置に依存する。** 別々のモジュールが同じ局所名で構造の違う型を
    /// export していると、hover はどちらも `User` と返す。綴りだけを比べると、
    /// 構造も依存ドメインも違う 2 つが単一化可能に出る（偽陽性）。
    ///
    /// **並びを名前で固定する。** サーバが答えた順のままだと、同じ 2 つが尋ねた順で
    /// 等しくなったりならなかったりする。
    declarations: Vec<TypeDeclaration>,
    /// 綴りに残った型名のうち、宣言の場所が無く完全修飾名で同定したもの。**名前順**。
    /// **Java だけが持つ。** jdtls は JDK のソースの無い型に definition を答えない。
    ///
    /// **[`TypeSignature::declarations`] と混ぜない。** 場所まで辿れた型と、名前でしか言えない型を
    /// 構造の上で区別しておく（`rules/naming.md` の `traced type name`）。
    qualified_types: Vec<QualifiedTypeName>,
}

/// 比べるチャンクの型。**読んだ言語ごとに、持つ形が違う。**
///
/// **Why not（[`ChunkType`] に Rust のバリアントを足す）**: あちらは注釈を省ける位置ごとの
/// 型名を答える（TypeScript の推論を見分けるため）。Rust の関数は型を省けないので、
/// 答えを持たない問いに空の集合で答える枝が生える。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ComparedChunkType {
    TypeScript(ChunkType),
    Rust(RustCallable),
    Swift(SwiftCallable),
    Java(JavaCallable),
}

/// 正規化した型シグネチャと、**比較に残る綴りに現れた型名**。
///
/// **2 つを一緒に返す。** 残った型名が分かるのは正規化の途中だけだが、
/// 開けなかった型名がそこに現れたかを決めるのに要る。
/// [`TypeSignature`] に持たせると、**開けたかどうかで単一化の可否が変わってしまう**。
struct NormalizedSignature {
    signature: TypeSignature,
    /// 名前順。並びを綴りに任せると、同じ 2 つが尋ねた順で違う理由を出す。
    remaining_type_names: BTreeSet<String>,
    /// 比較に残る綴りに現れた型名のうち、**宣言を辿る相手になりうるもの**。名前順。
    ///
    /// **[`NormalizedSignature::remaining_type_names`] と別に持つ。** あちらは
    /// 綴りのまま持つ部分の中で束縛された名前まで数えるので、そのまま
    /// 「尋ねたか」を見ると**辿る相手が居ない名前を「尋ねていない」と答える**
    /// （`syntax::type_structure` の `SpelledBinders`）。
    traceable_type_names: BTreeSet<String>,
    /// 比較に残る綴りが、型の名前だけで書かれているか。
    ///
    /// **型名を数える 2 つでは掬えない。** `typeof localValue` の `localValue` は
    /// 型名のノードにならないので、どちらの集合にも入らないまま綴りで比べられる
    /// （`syntax::type_structure::Callable::names_only_types`）。
    names_only_types: bool,
    /// **注釈を省ける位置**それぞれに現れた型名のうち、宣言を辿る相手になりうるもの。
    /// 差し込む前の綴りを読めなければ `None`。
    ///
    /// **注釈が省かれていれば、ここに入った型名はソースのどこにも書かれていない**ので、
    /// 綴りで引く [`is_traced`] は別の出現の記録を返す（`rules/architecture.md`
    /// 「どこまでを「取れなかった」に数えるか」）。
    ///
    /// **読めなかったことを空の集合で表さない。** 型名が 1 つも無いことと、
    /// 数えられなかったことは別で、後者は注釈が省かれていれば「測れない」へ倒す
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    spelled_positions: Option<AnnotatablePositionNames>,
}

/// **サーバが返した綴りのまま**読んだ、注釈を省ける位置それぞれに現れる型名。
///
/// **数えるのは差し込む前。** 差し込みは綴りで引くので、**引数に書かれたエイリアスの
/// 右辺が、同じ綴りの推論された戻り値にも入る**。差し込んだ後で数えると、
/// 開かれた側が消えて「その位置に型名が無い」に見える。
struct AnnotatablePositionNames {
    /// 値の型の位置。名前順。
    value_type: BTreeSet<String>,
    /// 引数の位置ごと。**綴りに並んだ順**で、中は名前順。
    ///
    /// **並びを落とさない。** ソースの引数リストと添字で突き合わせる鍵がこれしか無い。
    parameters: Vec<BTreeSet<String>>,
}

impl NormalizedSignature {
    /// 件数の要約を剥がした綴りから組み立てる。
    ///
    /// `spelling` は hover が返した綴り。サーバごとに宣言形（`function decl(a: string): number`）と
    /// 値形（`const arrow: (a: string) => number`）の 2 通りがあり、どちらも同じ形へ直す。
    /// `traced` が持つ型エイリアスの右辺を、綴りを読む前に差し込む。
    ///
    /// 引数リストと戻り値の型を読み取れない綴りでは `None`。**空の引数リストで
    /// 埋めない**ので、後段は「引数が無い関数」と「読めなかった」を区別できる
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    ///
    /// **差し込むのは割った後。** どこが型名かを構文木で決めるには綴りが型として読める
    /// 必要があり、`(method)` などの接頭辞が付いたままでは読めない
    /// （[`SplitSignature::to_function_type`]）。ただしシグネチャ全体がエイリアスに
    /// 置き換わる形（`const aliased: Handler`）は引数リストを持たず**割れない**ので、
    /// そこだけ割る前に開く（[`opened_annotation_of`]）。
    fn from_spelling(spelling: &str, traced: &TracedTypeNames) -> Option<Self> {
        let resolved = traced.resolved();
        let flattened = flattened(spelling);
        let read = match AccessorSpelling::from_spelling(&flattened) {
            Some(accessor) => accessor.to_chunk_type(resolved)?,
            None => ChunkType::Callable(callable_read_of(&flattened, resolved)?),
        };

        // **数えるのは付け替えの前。** 付け替えた後の綴り（`%0`）は型として読めないので、
        // 綴りのまま持っている部分から型名を拾えなくなる
        let remaining_type_names = remaining_type_names_of(&read)?;
        let traceable_type_names = traceable_type_names_of(&read)?;
        let spelled_positions = spelled_annotatable_position_names_of(&flattened);
        let names_only_types = read.names_only_types()?;

        let signature = TypeSignature {
            chunk_type: ComparedChunkType::TypeScript(read.normalized()?),
            declarations: declarations_named_in(&remaining_type_names, traced.declared()),
            qualified_types: Vec::new(),
        };

        Some(Self {
            signature,
            remaining_type_names,
            traceable_type_names,
            names_only_types,
            spelled_positions,
        })
    }
}

/// 呼べる型として読んだ、まだ付け替えていない形。呼べる型として読めなければ `None`。
///
/// `flattened` は空白を畳んだ綴り。
///
/// **シグネチャ全体がエイリアスに置き換わる形（`const aliased: Handler`）は
/// 引数リストを持たず割れない**ので、そこだけ割る前に開く（[`opened_annotation_of`]）。
fn callable_read_of(flattened: &str, resolved: &ResolvedTypes) -> Option<Callable> {
    let opened = opened_annotation_of(flattened, resolved);
    let written = SplitSignature::from_spelling(&opened)?;

    // 差し込みは型 1 つ分の綴りに対して行うので、接頭辞を落として呼べる型へ組み直す
    let opened = opened_spelling_of(&written.to_callable_type()?, resolved)?;

    Callable::from_spelling(&opened)
}

/// 比較に残る型の綴りに現れる型名を、名前順に集める。
/// 綴りのまま持っている部分を読めなければ `None`。
///
/// `read` は差し込みを終えて構造として読んだ、まだ付け替えていないチャンクの型。
///
/// **見るのは差し込んだ後。** 差し込みで消えた名前まで数えると、どちらも `number` に
/// 開かれた 2 つが宣言の場所の違いで別物になり、**エイリアスを開いた意味が消える**。
///
/// **Why not（シグネチャ全体の綴りを渡す）**: そこには正規化で落ちる関数の名前が
/// 含まれる。名前が型名と同じ綴りで型引数を取ると（`function Amount<T>(…)`）、
/// **比較には残らない綴りを根拠に別物と答える**ことになる。構造から採れば、
/// 型が書かれる場所だけを歩くのでその名前は入らない。
fn remaining_type_names_of(read: &ChunkType) -> Option<BTreeSet<String>> {
    Some(
        read.type_names()?
            .into_iter()
            .filter(|name| !PREDEFINED_TYPES.contains(&name.as_str()))
            .collect(),
    )
}

/// 比較に残る型の綴りに現れる型名のうち、**宣言を辿る相手になりうるもの**を名前順に集める。
/// 綴りのまま持っている部分を読めなければ `None`。
///
/// [`remaining_type_names_of`] との違いは、**綴りのまま持つ部分の中で束縛された名前**
/// （`infer U` / マップ型の `K in …`）を外すところだけ。型変数と同じく**辿る相手が居ない**ので、
/// 数えると注釈を書いてあるジェネリック関数まで「尋ねていない」側へ落ちる
/// （`syntax::type_structure` の `SpelledBinders`）。
fn traceable_type_names_of(read: &ChunkType) -> Option<BTreeSet<String>> {
    Some(
        read.traceable_type_names()?
            .into_iter()
            .filter(|name| !PREDEFINED_TYPES.contains(&name.as_str()))
            .collect(),
    )
}

/// **サーバが返した綴りのまま**読んだ、注釈を省ける位置それぞれに現れる型名のうち、
/// 宣言を辿る相手になりうるもの。差し込む前の綴りをチャンクの型として読めなければ `None`。
///
/// `flattened` は空白を畳んだ、接頭辞の付いたままの綴り。
///
/// **差し込みを通さない。** 差し込みは綴りで引くので、引数に書かれたエイリアスの右辺が
/// **同じ綴りの、推論された戻り値にも入る**。差し込んだ後で数えると、開かれた側が
/// 型名として残らず「その位置に型名が無い」に見える（`type Receipt = …` を引数に注釈し、
/// 別モジュールの同名の型を返す関数がこれで単一化可能に出ていた）。
///
/// [`traceable_type_names_of`] と同じくキーワードの型を外す。**`function f(x: A) { return 1; }`
/// の推論された戻り値（`number`）まで数えると、注釈を省いただけで測れない側へ落ちる。**
///
/// **Why not（差し込んだ後の構造から数える）**: 残りの 2 つの集合と同じ経路で済むが、
/// 上のとおり**差し込みが出現を区別しない**ので、この Issue が塞ぐはずの穴が
/// エイリアス越しにそのまま残る。
fn spelled_annotatable_position_names_of(flattened: &str) -> Option<AnnotatablePositionNames> {
    let spelled = ResolvedTypes::default();
    let read = match AccessorSpelling::from_spelling(flattened) {
        Some(accessor) => accessor.to_chunk_type(&spelled)?,
        None => ChunkType::Callable(callable_read_of(flattened, &spelled)?),
    };

    Some(AnnotatablePositionNames {
        value_type: traceable_names_only(read.value_type_names()?),
        parameters: read
            .parameter_type_names()?
            .into_iter()
            .map(traceable_names_only)
            .collect(),
    })
}

/// キーワードの型を外した型名。
///
/// **どこで書かれても同じ型を指す**ので、注釈が省かれた位置に出ても綴りのまま比べてよい
/// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
fn traceable_names_only(names: BTreeSet<String>) -> BTreeSet<String> {
    names
        .into_iter()
        .filter(|name| !PREDEFINED_TYPES.contains(&name.as_str()))
        .collect()
}

/// その型名たちの宣言だけを、名前順に選び出す。
///
/// **並びを宣言の側に任せない**（型名が書かれた順のままだと、同じ 2 つが並びの違いで
/// 等しくなくなる余地が残る）。
fn declarations_named_in(
    names: &BTreeSet<String>,
    declarations: &[TypeDeclaration],
) -> Vec<TypeDeclaration> {
    names
        .iter()
        .filter_map(|name| {
            declarations
                .iter()
                .find(|declaration| declaration.name() == name.as_str())
        })
        .cloned()
        .collect()
}

/// 引数リストの手前の綴りが表す、呼び出しの仕方。
///
/// hover は構築シグネチャを、宣言形なら `constructor Result(value: string): Result`、
/// 値形なら `new (value: string) => Result` と返す（実測）。
///
/// **Why（接頭辞を見てよい理由）**: ここで見分けたいのは「`new` が要るか」の 2 択で、
/// 綴りはこの 2 つで尽きる。`(method)` / `(property)` のように**この先増える一覧では
/// ない**ので、[`SplitSignature`] が接頭辞を列挙しない判断とは別の話になる。
fn signature_kind_of(prefix: &str) -> SignatureKind {
    let prefix = prefix.trim();
    let declared = prefix.split_whitespace().next() == Some(CONSTRUCTOR_KEYWORD);
    let annotated = prefix.split_whitespace().next_back() == Some(NEW_KEYWORD);

    if declared || annotated {
        return SignatureKind::Construct;
    }
    SignatureKind::Call
}

/// 空白の連なりを 1 つに畳んだ綴り。**引用符の中は畳まない。**
///
/// TS のサーバはオブジェクト型リテラルを複数行に展開して返す
/// （`<T extends {\n    id: string;\n}, U>`）。改行と字下げが残ったままだと、
/// 同じ型が書かれ方の違いで別物になる。
///
/// **Why not（一律に畳む）**: 文字列リテラル型の中の空白は型の一部で、`"a b"` と
/// `"a  b"` は別の型。一律に畳むと**別の型が同じ形になり、単一化できると答えてしまう。**
fn flattened(text: &str) -> String {
    let mut flattened = String::new();
    let mut quote = QuoteState::new();
    let mut after_whitespace = false;

    for character in text.chars() {
        if quote.is_inside(character) {
            flattened.push(character);
            continue;
        }

        if character.is_whitespace() {
            after_whitespace = true;
            continue;
        }

        // 先頭の空白は落とす。末尾の空白は次の文字が来ないので、そもそも書き出されない。
        if after_whitespace && !flattened.is_empty() {
            flattened.push(' ');
        }
        after_whitespace = false;
        flattened.push(character);
    }

    flattened
}

/// 型 1 つ分の綴りに書かれた型名を、解決後の綴りへ開いた文字列。
/// 型として読めない綴りでは `None`。
///
/// **どこが型名かは構文木が決める**（`syntax::type_spelling`）。綴りを識別子の単位で歩くと、
/// メンバー名・メソッド名・`typeof` の後ろの値の名前まで同じ顔をするので、
/// **差し替えない位置を出た形ごとに数え上げる**ことになる。
///
/// **読めなかったことを綴りで埋めない。** 元の綴りへ落とすと、そこに何が書かれているかを
/// 確かめられないまま比較へ進み、**確かめられなかったことを答えとして出す**ことになる
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
///
/// **開いた綴りも畳んでから差し込む。** 宣言の hover は複数行で返ることがあり
/// （`type Shape = {\n id: string;\n}`）、畳まずに差し込むと同じ型が書かれ方の違いで
/// 別物になる（[`flattened`]）。
fn opened_spelling_of(spelling: &str, resolved: &ResolvedTypes) -> Option<String> {
    let opened = |name: &str| {
        resolved
            .resolved_of(name)
            .filter(|opened| is_site_independent(opened))
            .map(flattened)
    };

    substituted_spelling_of(spelling, opened)
}

/// シグネチャ全体が 1 つの型名に置き換わっている綴りを、その型名を開いた形にする。
///
/// `const aliased: Handler` は引数リストを持たないので、**開く前は
/// [`SplitSignature`] が割れない**。割れた綴りには手を触れない。
///
/// **開けなければ元の綴りを返す。** ここで読めなかった綴りは割る側でも割れないので、
/// [`NormalizedSignature::from_spelling`] が `None` を返す。**読めなかったことは
/// そこで出る**ので、この段で握りつぶしたことにはならない。
///
/// **Why not（いつでも注釈を開いてから割る）**: 割れる綴りでは、引数と戻り値が
/// それぞれ型 1 つ分として開かれる。手前でまとめて開くと同じ綴りを二度開くことになる。
fn opened_annotation_of(text: &str, resolved: &ResolvedTypes) -> String {
    let Some((named, annotated)) = annotation_of(text) else {
        return text.to_owned();
    };
    let Some(opened) = opened_spelling_of(annotated, resolved) else {
        return text.to_owned();
    };

    format!("{named}{opened}")
}

/// シグネチャ全体が 1 つの型に置き換わっている綴りを、名前までの部分と型の部分に割る。
///
/// 引数リストを持つ綴り（[`SplitSignature`] が割れる）と、top level に `:` を持たない
/// 綴りでは `None`。**開く側と、開けなかった理由を引く側が同じ判断を要る**ので、
/// どちらにも同じ割り方を書かない。
fn annotation_of(text: &str) -> Option<(&str, &str)> {
    if SplitSignature::from_spelling(text).is_some() {
        return None;
    }

    let separator = SignatureScan::new(text).top_level_index_of(':')?;

    Some((text.get(..=separator)?, text.get(separator + 1..)?))
}

/// その綴りが、どこに書かれていても同じ型を指すか。
///
/// 開いた綴りに**別の場所で宣言された名前が残る**ことがある。サーバは型エイリアスを
/// 辿って展開するが、`interface` / `class` はそこで止まり、`type Boxed = Local` の
/// ように名前のまま返る（typescript-language-server 6.0.0 で実測）。
///
/// **残った名前は、その宣言のあるファイルでしか意味が決まらない。** 別々のモジュールが
/// それぞれの `Local` を宣言していると、どちらも `Local` に開かれて**別の型が
/// 単一化可能と出る**（偽陽性）。`Local[]` でも `{ x: Local }` でも同じことが起きるので、
/// 綴りの形ではなく**名前が残っているかどうか**で見る。
///
/// 数える相手は [`declared_type_names_of`] が決める。
///
/// **型名にならない依存もある。** 値の名前（`typeof localValue`）・計算されたキー
/// （`{ [key]: string }`）・モジュールの指定子（`import("./local")`）・`this` 型で、
/// どれも名前を数えるだけでは掬えないのに**指す先は書いた人の位置で決まる**。
/// そこは `syntax::type_spelling` の `names_only_types` が見る。
///
/// **読めない綴りは通さない。** そこに何が書かれているかを確かめられていないので、
/// 「名前が 1 つも無い」と同じには扱えない
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
///
/// **Why not（残った名前もその宣言まで辿る）**: 辿るには宣言のあるファイルを
/// 構文木にするところから始まり、綴りではなく位置で差し込む形になる（Issue #133）。
fn is_site_independent(spelling: &str) -> bool {
    // **束縛された値の名前を渡さない。** 見ているのは差し込む側の綴りで、
    // **差し込み先が何を束縛しているかはここでは分からない**。`typeof x` を含む綴りを
    // 通すと、`x` の束縛が無い位置（引数の型）へ差し込んで壊れる。**同じ一覧を、
    // 安全な倒れ方が違う 2 箇所で使い回さない**（`rules/coding.md`）
    let (Some(names), Some(names_only_types)) = (
        declared_type_names_of(spelling),
        names_only_types(spelling, &BTreeSet::new()),
    ) else {
        return false;
    };
    let holds_a_declared_name = !names.is_empty();

    !holds_a_declared_name && names_only_types
}

/// その綴りに残っている、どこかで宣言された型の名前。型として読めない綴りでは `None`。
///
/// **どこが型名かは構文木が決める**（`syntax::type_spelling`）。メンバー名・メソッド名・
/// `typeof` の後ろの値の名前・文字列リテラル型の中身は、そもそも型名のノードにならない。
/// 数えないのは [`PREDEFINED_TYPES`] に載っている語だけ。
///
/// **束縛された名前も数える。** 束縛は綴りごとに 1 つの集合で見ているので、同じ綴りの
/// 束縛が外側の名前を隠す（`(<Local>() => Local) & Local` の末尾の `Local`）。
/// 外すと**辿る名前が残っていない**と答えてしまう（偽陽性）ので、
/// 差し替える側とは別の一覧を使う。倒れる向きは偽陰性になる。
///
/// **読めなかったことを空の集合で表さない。** 名前が 1 つも無いことと、名前を数えられな
/// かったことは別で、[`is_site_independent`] が通すのは前者だけ。
fn declared_type_names_of(spelling: &str) -> Option<BTreeSet<String>> {
    Some(
        type_name_spans_of(spelling)?
            .into_iter()
            .filter_map(|span| spelling.get(span))
            .filter(|name| !PREDEFINED_TYPES.contains(name))
            .map(str::to_owned)
            .collect(),
    )
}

/// 引用符の中にいるかどうかを、文字を 1 つずつ読みながら追う。
///
/// 畳む側（[`flattened`]）と深さを数える側（[`SignatureScan`]）が同じ判断を要るので、
/// **どちらにも同じ状態を持たせない**ために切り出してある。
struct QuoteState {
    open: Option<char>,
    escaped: bool,
}

impl QuoteState {
    fn new() -> Self {
        Self {
            open: None,
            escaped: false,
        }
    }

    /// その文字が引用符の**中**にあるか。開き引用符そのものは中に数えない。
    ///
    /// 閉じるのは**エスケープされていない**同じ引用符だけ。`"a\"  b"` の `\"` で
    /// 閉じてしまうと、そこから先が引用符の外として扱われ、
    /// **リテラルの中の空白が畳まれる / 中の区切りで型を切る**。
    fn is_inside(&mut self, character: char) -> bool {
        let Some(open) = self.open else {
            if matches!(character, '"' | '\'' | '`') {
                self.open = Some(character);
                self.escaped = false;
            }
            return false;
        };

        let escaped = self.escaped;
        self.escaped = character == '\\' && !escaped;

        if character == open && !escaped {
            self.open = None;
        }
        true
    }
}

/// 綴りの中の 1 文字と、**その文字の外側**の深さ。
///
/// 開き括弧とそれに対応する閉じ括弧が同じ深さになる。
struct ScannedCharacter {
    index: usize,
    character: char,
    depth: usize,
}

/// 綴りを 1 文字ずつ、括弧の深さを添えて見たもの。
///
/// 引用符の中の文字は含めない。**文字列リテラル型 `"a, b"` の中の区切りを、
/// 型の区切りと取り違えないため。**
///
/// `=>` の `>` は閉じ括弧として数えない。型の中には `(cb: () => void, b: string)` の
/// ように矢印が現れ、これを数えると以降の深さがずれる。
struct SignatureScan {
    characters: Vec<ScannedCharacter>,
}

impl SignatureScan {
    fn new(text: &str) -> Self {
        let mut characters = Vec::new();
        let mut depth: usize = 0;
        let mut quote = QuoteState::new();
        let mut previous = ' ';

        for (index, character) in text.char_indices() {
            if quote.is_inside(character) {
                previous = character;
                continue;
            }

            let closes =
                matches!(character, ')' | ']' | '}') || (character == '>' && previous != '=');
            if closes {
                depth = depth.saturating_sub(1);
            }

            characters.push(ScannedCharacter {
                index,
                character,
                depth,
            });

            if matches!(character, '(' | '[' | '{' | '<') {
                depth += 1;
            }
            previous = character;
        }

        Self { characters }
    }

    /// 深さ 0 にある最初の `separator` の位置。無ければ `None`。
    fn top_level_index_of(&self, separator: char) -> Option<usize> {
        self.characters
            .iter()
            .find(|scanned| scanned.character == separator && scanned.depth == 0)
            .map(|scanned| scanned.index)
    }

    /// 深さ 0 にある最後の `target` の位置。無ければ `None`。
    fn last_top_level_index_of(&self, target: char) -> Option<usize> {
        self.characters
            .iter()
            .rfind(|scanned| scanned.character == target && scanned.depth == 0)
            .map(|scanned| scanned.index)
    }

    /// `position` 番目の開き括弧に対応する、閉じ括弧の位置。
    ///
    /// 同じ深さに戻った最初の閉じ括弧が対応する相手になる。
    fn closing_index_after(&self, position: usize, depth: usize) -> Option<usize> {
        self.characters
            .get(position + 1..)?
            .iter()
            .find(|scanned| scanned.character == ')' && scanned.depth == depth)
            .map(|scanned| scanned.index)
    }
}

/// 綴りを引数リストの括弧組で 3 つに割った形。
///
/// **割った先で読むものが違う。** 手前には型変数の宣言と呼び出しの仕方、
/// 中には引数、後ろには戻り値の型がある。
struct SplitSignature<'text> {
    /// 括弧組の手前。
    prefix: &'text str,
    /// 括弧組の中身。
    parameter_list: &'text str,
    /// 括弧組の後ろ。
    after_parameters: &'text str,
}

impl<'text> SplitSignature<'text> {
    /// 引数リストの括弧組を見つけて割る。見つからなければ `None`。
    ///
    /// 引数リストとみなすのは、**閉じ括弧の後ろが `:` か `=>` になる最初の括弧組**。
    ///
    /// `text` は綴りであれば何でもよい。[`SignatureText`] だけでなく、エイリアスを
    /// 差し込んだ後の綴り・関数型へ組み直した綴り・型 1 つ分の綴り
    /// （[`normalized_type`]）も受ける。**`signature text` に限らないので名前に出さない**
    /// (`rules/naming.md`「名前と実体を一致させる」)。
    ///
    /// **Why not（`(method)` などの接頭辞を列挙して剥がす）**: hover の接頭辞は
    /// `(method)` / `(property)` / `(local function)` / `function` / `const` と
    /// サーバごとに増える。列挙から漏れた 1 つが、黙って比較を壊す。
    fn from_spelling(text: &'text str) -> Option<Self> {
        let scan = SignatureScan::new(text);

        for (position, scanned) in scan.characters.iter().enumerate() {
            if scanned.character != '(' || scanned.depth != 0 {
                continue;
            }

            let Some(close) = scan.closing_index_after(position, scanned.depth) else {
                continue;
            };
            let after_parameters = text.get(close + 1..)?;
            let follows = after_parameters.trim_start();

            if follows.starts_with(':') || follows.starts_with("=>") {
                return Some(Self {
                    prefix: text.get(..scanned.index)?,
                    parameter_list: text.get(scanned.index + 1..close)?,
                    after_parameters,
                });
            }
        }

        None
    }

    /// 引数リストの後ろに書かれた戻り値の型。読み取れなければ `None`。
    ///
    /// 宣言形は `): number`、値形は `) => number` と区切りが違う。**どちらの区切りだったかは
    /// 持たない。** 同じ型を指す 2 通りの書かれ方で、比較でも出力でも分岐しないため
    /// (`rules/coding.md`「まだ動かない選択肢を enum に並べない」)。
    fn return_type(&self) -> Option<&'text str> {
        let follows = self.after_parameters.trim_start();
        let annotated = follows
            .strip_prefix("=>")
            .or_else(|| follows.strip_prefix(':'))?;
        let return_type = annotated.trim();

        if return_type.is_empty() {
            return None;
        }
        Some(return_type)
    }

    /// 引数リストの手前に書かれた型変数の宣言の綴り。`<` と `>` は含めない。
    ///
    /// 宣言が無ければ `None`。
    fn type_parameter_list(&self) -> Option<&'text str> {
        let prefix = self.prefix.trim_end();
        if !prefix.ends_with('>') {
            return None;
        }

        // 深さ 0 にある最後の `<` が、末尾の `>` の相手。`Map<string, X>` のような
        // 入れ子は深さで外れ、`Foo<A>.bar<T>` のように 2 組並んでも後ろが選ばれる。
        let open = SignatureScan::new(prefix).last_top_level_index_of('<')?;

        prefix.get(open + 1..prefix.len() - '>'.len_utf8())
    }

    /// 割った 3 つを、型 1 つ分として読める呼べる型の綴りへ組み直す。
    /// 戻り値の型を読み取れなければ `None`。
    ///
    /// **接頭辞のうち、綴りに残すのは呼び出しの仕方だけ。** `(method)` や
    /// `constructor` は型の綴りではないので型として読ませる形には残せないが、
    /// **`new` が要るかは型の一部**なので、値形の綴り（`new (a: string) => R`）へ寄せる。
    ///
    /// **Why（型として読める形へ直す）**: 型名の差し替えも構造として読むのも構文木で
    /// 位置を決めるので、綴りが型として読めることが要る（`syntax::type_spelling` /
    /// `syntax::type_structure`）。宣言形と値形の 2 通りをここで 1 つの形へ寄せると、
    /// 後ろは 1 つの形だけを読めばよくなる。
    fn to_callable_type(&self) -> Option<String> {
        let constructed = match signature_kind_of(self.prefix) {
            SignatureKind::Construct => format!("{NEW_KEYWORD} "),
            SignatureKind::Call => String::new(),
        };
        let declarations = match self.type_parameter_list() {
            Some(declarations) => format!("<{declarations}>"),
            None => String::new(),
        };

        Some(format!(
            "{constructed}{declarations}({}) => {}",
            self.parameter_list,
            self.return_type()?
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::semantics::resolved_type::{
        QualifiedTypeName, UnopenedTypeName, is_swift_standard_library_site,
    };
    use crate::syntax::java_qualified_name::JavaQualifiedTypeName;
    use crate::syntax::swift_callable::{SwiftAliasSource, SwiftTypeResolution};
    use crate::test_support::{declaration_site, overload_count, signature_text};

    /// テストが渡す綴りは読み取れる前提で組み立てる。**書かれた型名はすべて辿れた前提。**
    ///
    /// **本番では、`syntax` が集めた型名は必ず尋ねる**（`pipeline` が
    /// `Chunk::type_references` を渡す）。辿った記録がまったく無い型名が比較に残るのは
    /// **書かれていないか、集める場所の一覧から漏れたとき**なので、そちらは
    /// [`TypeSignatureOutcome::UntracedTypeName`] の側のテストで見る。
    fn signature(text: &str) -> OverloadSet {
        signature_tracing(text, &tracing_all(text))
    }

    /// その綴りに現れる識別子を、すべて同じ場所で宣言されたことにした結果。
    ///
    /// **多めに宣言してよい。** 比較に残る綴りに現れない名前の宣言は
    /// [`declarations_named_in`] が落とすので、答えを変えない。
    fn tracing_all(text: &str) -> TracedTypeNames {
        let declarations = identifiers_of(text)
            .into_iter()
            .map(|name| declared(&name, "/repo/src/written.ts", 1))
            .collect();

        TracedTypeNames::new(declarations, Vec::new())
    }

    /// その綴りに現れる識別子。**型名かどうかは見分けない**（[`tracing_all`]）。
    ///
    /// 修飾された型名（`money.Amount`）は**そのままの綴りと、`.` で割った先の両方**を
    /// 返す。集める側が 1 つとして数えるのは前者だが（`syntax::type_reference`）、
    /// 多めに宣言しても答えは変わらない。
    fn identifiers_of(text: &str) -> Vec<String> {
        let qualified = text.split(|character: char| {
            !character.is_ascii_alphanumeric() && character != '_' && character != '.'
        });

        qualified
            .flat_map(|word| std::iter::once(word).chain(word.split('.')))
            .filter(|word| {
                word.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
            })
            .map(str::to_owned)
            .collect()
    }

    /// 値の型の注釈だけを省き、引数はすべて注釈してある宣言。
    ///
    /// `parameters` は**綴りに並ぶ引数の数**。ソースの引数の数と揃っていないと
    /// `semantics` は引数の位置すべてを省かれた扱いへ倒すので、綴りに合わせる。
    fn omitting_value_type(parameters: usize) -> AnnotatedPositions {
        declaring(
            TypeAnnotation::Omitted,
            &vec![TypeAnnotation::Written; parameters],
        )
    }

    /// 位置ごとの注釈の有無をそのまま持つ宣言。`parameters` は綴りに並ぶ順。
    fn declaring(value_type: TypeAnnotation, parameters: &[TypeAnnotation]) -> AnnotatedPositions {
        AnnotatedPositions::Declared {
            value_type,
            parameters: parameters.to_vec(),
        }
    }

    /// 解決した型名を差し込んでから組み立てる。**書かれた型名はすべて辿れた前提**
    /// （[`signature`] と同じ理由）。
    fn signature_with(text: &str, resolved: &ResolvedTypes) -> OverloadSet {
        signature_tracing(text, &tracing_all(text).with_resolved(resolved.clone()))
    }

    /// 綴りに書かれた型名の宣言まで持たせて組み立てる。
    fn signature_declaring(text: &str, declarations: &[TypeDeclaration]) -> OverloadSet {
        signature_tracing(
            text,
            &TracedTypeNames::new(declarations.to_vec(), Vec::new()),
        )
    }

    /// 型名を辿った結果を渡して組み立てる。
    fn signature_tracing(text: &str, traced: &TracedTypeNames) -> OverloadSet {
        let TypeSignatureOutcome::Normalized(signature) = normalized_outcome_of(
            &signature_text(text),
            &AnnotatedPositions::AllWritten,
            traced,
        ) else {
            panic!("テストが渡す綴りは読み取れる: {text}");
        };

        signature
    }

    /// その綴りを読み解けなかったか。
    fn unreadable(text: &str) -> bool {
        normalized_outcome_of(
            &signature_text(text),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        ) == TypeSignatureOutcome::UnreadableSignature
    }

    /// 型名 1 つ分を、宣言まで辿って開いた結果。
    fn tracing_one(name: &str, spelling: &str, path: &str) -> TracedTypeNames {
        TracedTypeNames::new(vec![declared(name, path, 1)], Vec::new())
            .with_resolved(resolving(name, spelling))
    }

    /// 開けなかった型名 1 つ分。
    fn unopened(name: &str, reason: UnopenedReason) -> UnopenedTypeName {
        UnopenedTypeName::new(name.to_owned(), reason)
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_a_type_name_never_traced_is_unmeasurable() {
        // 戻り値の注釈を省くと、hover の綴りに構文木のどこにも無い型名が現れる。
        // 綴りのまま比べると、別々のファイルの同じ綴りが単一化可能に出る（偽陽性）
        let outcome = normalized_outcome_of(
            &signature_text("const build: (x: number) => Result"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_a_value_name_is_unmeasurable() {
        // `typeof localValue` は型名のノードにならないので、辿る位置を作れない。
        // 綴りのまま比べると、構造の違う 2 つの `localValue` が単一化可能に出る（偽陽性）
        let outcome = normalized_outcome_of(
            &signature_text("function currentValue(): typeof localValue"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_querying_its_own_parameter_is_normalized() {
        // 対照は 1 つ上のテスト。同じ `typeof` の後ろでも、**このシグネチャの引数**を
        // 指す名前は、どのファイルに書かれていても同じ引数を指すので落とさない
        let outcome = normalized_outcome_of(
            &signature_text("function same(x: string): typeof x"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_a_computed_key_is_unmeasurable() {
        let outcome = normalized_outcome_of(
            &signature_text("function shaped(): { [key]: string }"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_a_this_type_is_unmeasurable() {
        // `this` が指すのは囲むクラスなので、綴りが一致しても同じ型とは限らない
        let outcome = normalized_outcome_of(
            &signature_text("function chained(): this"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_return_type_name_written_as_a_parameter_is_unmeasurable()
     {
        // #187 の形。引数に書かれた `Amount` は辿れているが、**戻り値の `Amount` は
        // 別の出現**で、注釈を省いた以上ソースのどこにも無い。綴りで引くと
        // 引数側の記録が乗り、別々のモジュールの `Amount` が単一化可能に出る（偽陽性）
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): Amount"),
            &omitting_value_type(1),
            &tracing_all("Amount"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_return_type_opened_from_a_parameter_alias_is_unmeasurable()
     {
        // 引数に書かれた `Amount` が開けるエイリアスだと、差し込みは**綴りで引く**ので
        // 推論された戻り値の `Amount` にも右辺が入る。差し込んだ後で数えると
        // 値の型に型名が残らず、エイリアス越しに偽陽性がそのまま通る
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): Amount"),
            &omitting_value_type(1),
            &tracing_one("Amount", "{ shared: number }", "/repo/src/written.ts"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_omitting_its_value_type_answers_that_before_a_missing_record()
     {
        // 2 つの枝に同時に当たる形（値の型の注釈が省かれていて、引数の `Missing` にも
        // 記録が無い）。**確かめてある理由のほうを出す。** 記録が無いほうを先に出すと、
        // 注釈が無いと確かめてあるのに「区別できない」という文で覆うことになる
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Missing): Amount"),
            &omitting_value_type(1),
            &TracedTypeNames::default(),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_the_same_signature_with_a_written_return_type_is_normalized() {
        // 対照は上のテスト。注釈の有無だけが違う。**注釈を書いてある関数まで
        // 測れない側へ落とすと、この Issue が塞ぐはずの穴より広く効く**
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): Amount"),
            &AnnotatedPositions::AllWritten,
            &tracing_all("Amount"),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_keyword_return_type_is_normalized() {
        // 推論された戻り値がキーワードの型なら、どこで書かれても同じ型を指す。
        // 注釈を省いたことだけを根拠に落とすと、**戻り値が `void` の関数が
        // まとめて測れない側へ落ちる**
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): void"),
            &omitting_value_type(1),
            &tracing_all("Amount"),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_its_own_type_variable_is_normalized() {
        // 推論された戻り値が自分の型変数なら辿る相手が居ない。数えると、
        // **注釈を省いたジェネリック関数がまとめて測れない側へ落ちる**
        let outcome = normalized_outcome_of(
            &signature_text("function build<T>(a: T): T"),
            &omitting_value_type(1),
            &TracedTypeNames::default(),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_type_variable_bound_outside_it_is_unmeasurable()
     {
        // そのシグネチャが宣言していない型変数は、辿る相手が**外に居る**。自分の型変数と
        // 同じに扱って値の型から落とすと、注釈を省いた戻り値に出た `Outer` が
        // 別のファイルの同じ綴りと重なる（偽陽性）。**辿った記録があっても倒す**ので、
        // ここを落とすと `Normalized` になる
        let outcome = normalized_outcome_of(
            &signature_text("const build: (x: number) => Outer"),
            &omitting_value_type(1),
            &tracing_all("Outer"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_getter_inferring_its_type_is_unmeasurable() {
        // アクセサはメンバーとしての型がまるごと値の型。読む側は `get value(): T` の `T`
        let outcome = normalized_outcome_of(
            &signature_text("(getter) Holder.value: Amount"),
            &omitting_value_type(0),
            &tracing_all("Amount"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_setter_inferring_its_type_is_unmeasurable() {
        // 書く側の値の型は `set value(next: T)` の `T`。**戻り値を注釈できないので、
        // 戻り値の注釈の有無で決めると setter がまとめて落ちる**
        let outcome = normalized_outcome_of(
            &signature_text("(setter) Holder.value: Amount"),
            &declaring(TypeAnnotation::Omitted, &[TypeAnnotation::Omitted]),
            &tracing_all("Amount"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_parameter_type_name_written_as_the_value_type_is_unmeasurable()
     {
        // 既定値つきの引数は注釈を省ける。戻り値を注釈してあっても、**引数の `Receipt` は
        // 推論された別の出現**なので、綴りで引くと戻り値側の記録が乗り、
        // 別々のモジュールの `Receipt` が単一化可能に出る（偽陽性）
        let outcome = normalized_outcome_of(
            &signature_text("function echo(received?: Receipt): Receipt"),
            &declaring(TypeAnnotation::Written, &[TypeAnnotation::Omitted]),
            &tracing_all("Receipt"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_an_inferred_parameter_without_any_record_is_not_blamed_on_the_annotation()
     {
        // 対照は 1 つ上のテスト。引数の注釈が無いのは同じだが、**記録が 1 つも無い**。
        // 引数の型は**チャンクの外に書かれた注釈**から来ることがある（名前付き関数式が
        // 代入先の注釈から受け取る形）ので、「注釈を書くと辿れる」と出すと
        // 注釈を書いてある利用者に嘘の案内になる
        let outcome = normalized_outcome_of(
            &signature_text("function inner(figure: Shape): void"),
            &declaring(TypeAnnotation::Omitted, &[TypeAnnotation::Omitted]),
            &TracedTypeNames::default(),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_the_same_signature_with_a_written_parameter_is_normalized() {
        // 対照は上のテスト。引数の注釈の有無だけが違う。**注釈を書いてある引数まで
        // 測れない側へ落とすと、この Issue が塞ぐはずの穴より広く効く**
        let outcome = normalized_outcome_of(
            &signature_text("function echo(received?: Receipt): Receipt"),
            &declaring(TypeAnnotation::Written, &[TypeAnnotation::Written]),
            &tracing_all("Receipt"),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_keyword_parameter_type_is_normalized() {
        // 既定値がキーワードの型を推論させる形（`period = 0`）。どこで書かれても同じ型を
        // 指すので、**注釈を省いたことだけを根拠に落とすと既定値つきの引数を持つ関数が
        // まとめて測れない側へ落ちる**
        let outcome = normalized_outcome_of(
            &signature_text(
                "function interval(period?: number, scheduler?: SchedulerLike): Observable",
            ),
            &declaring(
                TypeAnnotation::Written,
                &[TypeAnnotation::Omitted, TypeAnnotation::Written],
            ),
            &tracing_all("SchedulerLike Observable"),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_whose_parameter_count_differs_from_the_source_is_unmeasurable()
     {
        // 添字で対応が取れるのは数が揃ったときだけ。揃わないまま綴りで引くと、
        // **どの出現が書かれていないかを言えないまま**記録が乗る
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): void"),
            &declaring(TypeAnnotation::Written, &[]),
            &tracing_all("Amount"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::UnalignedParameters
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_an_unaligned_signature_without_parameter_type_names_is_normalized()
     {
        // 対照は上のテスト。数が揃わないのは同じだが、引数の位置に**辿る相手になる型名が
        // 無い**。揃わなかったことだけを根拠に落とすと、答えの出る形まで測れなくなる
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: number): void"),
            &declaring(TypeAnnotation::Written, &[]),
            &TracedTypeNames::default(),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_written_by_an_outer_type_is_normalized() {
        // 綴り全体が代入先の注釈で決まる形。**引数の数が揃わなくても**、どの位置の綴りも
        // ソースに書かれているので測れる
        let outcome = normalized_outcome_of(
            &signature_text("const handler: (a: Amount, b: Amount) => void"),
            &AnnotatedPositions::AllWritten,
            &tracing_all("Amount"),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_omitting_its_value_type_answers_that_before_unaligned_parameters()
     {
        // 2 つの枝に同時に当たる形。**確かめてある理由のほうを出す。** 揃わなかった側を
        // 先に出すと、注釈が無いと確かめてあるのに「言えない」という文で覆うことになる
        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): Amount"),
            &declaring(TypeAnnotation::Omitted, &[]),
            &tracing_all("Amount"),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::OmittedTypeAnnotation
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_inferring_a_return_type_answers_the_unopened_name_first()
     {
        // どちらも「測れない」だが、開けなかった理由のほうが利用者の次の手
        // （サーバを替える / ファイルを読めるようにする）に直結する
        let traced = TracedTypeNames::new(
            vec![declared("Amount", "/repo/src/written.ts", 1)],
            vec![unopened(
                "Amount",
                UnopenedReason::UnreadableDeclaringDocument,
            )],
        );

        let outcome = normalized_outcome_of(
            &signature_text("function build(a: Amount): Amount"),
            &omitting_value_type(1),
            &traced,
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::UnreadableDeclaringDocument
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_a_module_specifier_is_unmeasurable() {
        // 指定子は importer の位置から解決するので、同じ綴りが別の依存先を指す
        let outcome = normalized_outcome_of(
            &signature_text("function imported(): import(\"./local\").Thing"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_burying_a_value_name_in_a_type_argument_is_unmeasurable()
     {
        // 分解できた形の中にも綴りのまま持つ部分は残る。外側だけを見ると取りこぼす
        let outcome = normalized_outcome_of(
            &signature_text("function listed(): Array<typeof localValue>"),
            &AnnotatedPositions::AllWritten,
            &tracing_all("Array"),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_an_object_type_of_names_is_normalized() {
        // 対照。綴りのまま持つ部分があっても、型の名前だけで書かれていれば
        // どこで書かれていても同じ型を指すので落とさない
        let outcome = normalized_outcome_of(
            &signature_text("function shaped(): { id: string }"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_answers_the_unopened_name_before_the_site_dependent_spelling()
     {
        // どちらも「測れない」だが、開けなかった理由のほうが利用者の次の手に直結する
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        let outcome = normalized_outcome_of(
            &signature_text("function priced(a: Amount): typeof localValue"),
            &AnnotatedPositions::AllWritten,
            &traced,
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite,
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_answers_the_site_dependent_spelling_before_the_untraced_name()
     {
        // 綴りが型名でできていて初めて「その型名を辿れたか」に意味が出る。
        // 逆に置くと、注釈が書かれている綴りへ「注釈を書くと辿れる」と答えることになる
        let outcome = normalized_outcome_of(
            &signature_text("function mixed(a: Untraced): typeof localValue"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_using_only_its_own_type_variables_is_normalized() {
        // 型変数は辿る相手が居ないので、記録が無いのは当たり前。これを「尋ねていない」に
        // 数えると、ジェネリック関数がまとめて測れない側へ落ちる
        let outcome = normalized_outcome_of(
            &signature_text("function id<T>(x: T): T"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_written_with_keyword_types_alone_is_normalized() {
        let outcome = normalized_outcome_of(
            &signature_text("function len(a: string): number"),
            &AnnotatedPositions::AllWritten,
            &TracedTypeNames::default(),
        );

        assert!(matches!(outcome, TypeSignatureOutcome::Normalized(_)));
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_answers_the_unopened_name_before_the_untraced_one() {
        // どちらも「測れない」だが、開けなかった理由のほうが利用者の次の手に直結する
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        let outcome = normalized_outcome_of(
            &signature_text("function priced(a: Amount): Inferred"),
            &AnnotatedPositions::AllWritten,
            &traced,
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite,
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_keeping_an_unopened_type_name_is_unmeasurable() {
        // 開けていれば重なったかもしれないので、綴りのまま比べた結果を答えにしない
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("function halve(amount: Amount): Amount"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_without_the_unopened_type_name_is_normalized() {
        // 対照は上のテスト。同じ型名が同じ理由で開けなくても、比較に残る綴りに
        // 現れなければ答えを変えない
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("function halve(value: number): number"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::Normalized(signature("function halve(value: number): number"))
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_opening_the_type_name_is_normalized() {
        // 差し込みで綴りから消えた型名は、比較に残らないので測れないにしない
        let traced = TracedTypeNames::default()
            .with_resolved(resolving("Amount", "number"))
            .with_unopened(vec![unopened("Total", UnopenedReason::NoDeclarationSite)]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("function halve(amount: Amount): number"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::Normalized(signature("function halve(amount: number): number"))
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_signature_named_like_an_unopened_type_is_normalized() {
        // 関数の名前は正規化で落ちる。比較に残らない綴りを根拠に測れないと答えない
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("function Amount<T>(value: T): T"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::Normalized(signature("function Amount<T>(value: T): T"))
        );
    }

    #[test]
    fn test_normalized_outcome_of_two_unopened_type_names_answers_by_name_order() {
        // 尋ねた順に任せると、同じ綴りが巡ごとに違う理由を出す
        let traced = TracedTypeNames::default().with_unopened(vec![
            unopened("Total", UnopenedReason::UnreadableTypeDefinition),
            unopened("Amount", UnopenedReason::NoDeclarationSite),
        ]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("function halve(amount: Amount): Total"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_whole_signature_alias_that_is_unopened_says_why() {
        // 呼び出し可能なエイリアスが注釈全体を占める綴りは、**開けないと引数リストが
        // 現れず割れない**。読み解けなかったこととして出すと、直す先が
        // 「その型名を開けるようにする」ではなく dryguard 側の穴に見える
        let traced = TracedTypeNames::default().with_unopened(vec![unopened(
            "Scaling",
            UnopenedReason::TypeDefinitionNotProvided,
        )]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("const halveAmount: Scaling"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::TypeDefinitionNotProvided
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_an_unreadable_spelling_is_not_read_as_an_unopened_type_name() {
        // 対照は上のテスト。割れる綴りが読めないのは注釈の外に原因があるので、
        // 別の型名が開けていないことを理由にすると、別の原因を答えることになる
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("function broken(x: { id string }): Amount"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::UnreadableSignature
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_getter_is_read_as_the_type_it_reads() {
        // アクセサに返るのは**メンバーとしての型**。呼べる型として割らず、
        // 型 1 つ分として読む。メンバーの名前と持ち主の名前は比較に残らない
        assert_eq!(
            normalized_outcome_of(
                &signature_text("(getter) Holder.value: string"),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default()
            ),
            TypeSignatureOutcome::Normalized(signature("(getter) Other.kept: string"))
        );
    }

    #[test]
    fn test_a_getter_is_not_unifiable_with_a_setter_of_the_same_type() {
        // 対照は 1 つ上のテスト。読む側と書く側は差し替えられないので、
        // 同じ型でも共通化の候補としては重ねない
        assert!(!unifiable(
            "(getter) Holder.value: string",
            "(setter) Holder.value: string"
        ));
    }

    #[test]
    fn test_a_getter_holding_a_function_type_is_not_unifiable_with_a_method_of_the_same_arguments()
    {
        // チャンクはアクセサ関数（`() => ((a: string) => void)`）なのに、綴りは
        // プロパティとしての型を言う。割ると**同じ引数のメソッドと単一化可能に出る**
        assert!(!unifiable(
            "(getter) Holder.handler: (a: string) => void",
            "(method) Notifier.notify(a: string): void"
        ));
    }

    #[test]
    fn test_a_setter_holding_a_function_type_is_not_unifiable_with_a_method_of_the_same_arguments()
    {
        // getter と同じ形。書く側のアクセサも綴りはプロパティの型で、
        // チャンク（`((a: string) => void) => void`）とは 1 段ずれる
        assert!(!unifiable(
            "(setter) Holder.handler: (a: string) => void",
            "(method) Notifier.notify(a: string): void"
        ));
    }

    #[test]
    fn test_normalized_outcome_of_a_getter_keeping_an_unopened_type_name_is_unmeasurable() {
        // 呼べる型の綴りと同じ扱い。開けていれば重なったかもしれないので、
        // 綴りのまま比べた結果を答えにしない
        let traced = TracedTypeNames::default()
            .with_unopened(vec![unopened("Amount", UnopenedReason::NoDeclarationSite)]);

        assert_eq!(
            normalized_outcome_of(
                &signature_text("(getter) Holder.value: Amount"),
                &AnnotatedPositions::AllWritten,
                &traced
            ),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_getter_opening_the_type_name_is_normalized() {
        // 対照は 1 つ上のテスト。差し込みで綴りから消えた型名は比較に残らない
        assert_eq!(
            normalized_outcome_of(
                &signature_text("(getter) Holder.value: Amount"),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default().with_resolved(resolving("Amount", "number"))
            ),
            TypeSignatureOutcome::Normalized(signature("(getter) Holder.value: number"))
        );
    }

    #[test]
    fn test_two_getters_naming_one_spelling_declared_in_separate_files_are_not_unifiable() {
        // 綴りは書いた人の位置に依存する。宣言の場所を持たないと、別々のモジュールが
        // それぞれ export した `Local` を同じ型として重ねてしまう
        let billing = signature_declaring(
            "(getter) Invoice.user: User",
            &[declared("User", "/repo/src/billing/user.ts", 1)],
        );
        let report = signature_declaring(
            "(getter) Statement.user: User",
            &[declared("User", "/repo/src/report/user.ts", 1)],
        );

        assert!(!billing.is_unifiable_with(&report));
    }

    #[test]
    fn test_normalized_outcome_of_a_getter_whose_type_cannot_be_read_is_unreadable() {
        // 読めない綴りは dryguard 側の穴。アクセサだからという理由で
        // 別の答えにしない（測れる形になった後は、測れない理由も呼べる型と同じ）
        assert!(unreadable("(getter) Holder.value: { id string }"));
    }

    #[test]
    fn test_normalized_outcome_of_a_property_holding_a_function_type_is_still_normalized() {
        // 対照は上の 3 つ。**綴りの形は同じ**（`名前: 関数型`）だが、この位置の
        // チャンクはアロー関数自身なので、メンバーの型がそのままチャンクの型になる。
        // 接頭辞を見ずに `名前: 型` の形ごと落とすと、ここまで測れなくなる
        assert_eq!(
            normalized_outcome_of(
                &signature_text("(property) Holder.handler: (a: string) => void"),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default()
            ),
            TypeSignatureOutcome::Normalized(signature("(a: string) => void"))
        );
    }

    /// 綴りを並べた順に、呼べる型シグネチャの集合にする。
    fn overload_set(spellings: &[&str]) -> OverloadSet {
        let signatures = spellings
            .iter()
            .flat_map(|spelling| signature(spelling).into_signatures())
            .collect();

        OverloadSet::new(signatures).expect("テストが渡す綴りは 1 本以上")
    }

    #[test]
    fn test_normalized_outcome_of_a_spelling_summarizing_a_hidden_overload_is_not_normalized() {
        // 綴りが 1 本しか無いので、隠れているオーバーロードを取りに行けない。
        // 単一化可能と答えると、隠れている側が違う 2 つを共通化してよいと言うことになる
        assert_eq!(
            normalized_outcome_of(
                &signature_text("function overloaded(a: string): string (+1 overload)"),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default()
            ),
            TypeSignatureOutcome::OverloadSetMiscounted {
                counted: overload_count(2),
                found: 1
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_spelling_summarizing_several_hidden_overloads_counts_them_all()
    {
        // 複数形の要約。単数形だけを読むと、3 本のうち 1 本を答えにしてしまう
        assert_eq!(
            normalized_outcome_of(
                &signature_text("function overloaded(a: string): string (+2 overloads)"),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default()
            ),
            TypeSignatureOutcome::OverloadSetMiscounted {
                counted: overload_count(3),
                found: 1
            }
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_spelling_ending_in_a_parenthesis_is_still_read() {
        // 対照は上の 2 つ。末尾が閉じ括弧というだけで剥がすと、この綴りの戻り値の型が消える
        let parenthesized = "function load(a: string): (string | number)";

        assert_eq!(
            normalized_outcome_of(
                &signature_text(parenthesized),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default()
            ),
            TypeSignatureOutcome::Normalized(overload_set(&[parenthesized]))
        );
    }

    #[test]
    fn test_normalized_outcome_of_a_spelling_ending_in_another_summary_does_not_count_overloads() {
        // 対照は上の 3 つ。末尾の括弧組を数えている相手ごと剥がすと、オーバーロードを
        // 数えていない綴りまで「揃っていない」と答える
        assert_eq!(
            normalized_outcome_of(
                &signature_text("function tally(a: string): void (+1 note)"),
                &AnnotatedPositions::AllWritten,
                &TracedTypeNames::default()
            ),
            TypeSignatureOutcome::UnreadableSignature
        );
    }

    #[test]
    fn test_overload_sets_holding_the_same_signatures_in_the_same_order_are_unifiable() {
        let one = overload_set(&[
            "function overloaded(a: string): string",
            "function overloaded(a: number): number",
        ]);
        let other = overload_set(&[
            "function other(value: string): string",
            "function other(value: number): number",
        ]);

        assert!(one.is_unifiable_with(&other));
    }

    #[test]
    fn test_overload_sets_holding_the_same_signatures_in_another_order_are_not_unifiable() {
        // 対照は上のテスト。並べ替えただけの違い。TypeScript は書かれた順に突き合わせて
        // 最初に合ったものを採るので、`(a: string | number)` の呼び出しの解決先が変わる
        let one = overload_set(&[
            "function overloaded(a: string): string",
            "function overloaded(a: number): number",
        ]);
        let reordered = overload_set(&[
            "function other(a: number): number",
            "function other(a: string): string",
        ]);

        assert!(!one.is_unifiable_with(&reordered));
    }

    #[test]
    fn test_an_overload_set_is_not_unifiable_with_one_of_its_own_signatures() {
        // 隠れているオーバーロードを落として 1 本だけで比べると、これが単一化可能に出る
        let overloaded = overload_set(&[
            "function overloaded(a: string): string",
            "function overloaded(a: number): number",
        ]);
        let alone = overload_set(&["function other(a: string): string"]);

        assert!(!overloaded.is_unifiable_with(&alone));
    }

    #[test]
    fn test_an_overload_set_without_any_signature_cannot_be_made() {
        // 空を通すと、後段は「呼べる形が無い型」と読む。実際には 1 本も揃わなかった
        assert_eq!(OverloadSet::new(Vec::new()), None);
    }

    /// 型名 1 つ分の宣言。
    fn declared(name: &str, path: &str, line: usize) -> TypeDeclaration {
        TypeDeclaration::new(name.to_owned(), declaration_site(path, line))
    }

    /// 型名 1 つ分の解決。
    fn resolving(name: &str, spelling: &str) -> ResolvedTypes {
        ResolvedTypes::new([(name.to_owned(), spelling.to_owned())])
    }

    fn unifiable(one: &str, other: &str) -> bool {
        signature(one).is_unifiable_with(&signature(other))
    }

    #[test]
    fn test_signatures_querying_their_own_parameter_are_unifiable() {
        // `typeof x` の `x` は引数なので、指す先は書かれた場所ではなくシグネチャが決める
        assert!(unifiable(
            "function same(x: string): typeof x",
            "function alsoSame(x: string): typeof x"
        ));
    }

    #[test]
    fn test_signatures_querying_their_own_parameter_of_a_different_type_are_not_unifiable() {
        // 対照は 1 つ上のテスト。`typeof x` の綴りが同じでも、束縛した引数の型が違えば
        // 指す先の型が違う
        assert!(!unifiable(
            "function same(x: string): typeof x",
            "function other(x: number): typeof x"
        ));
    }

    #[test]
    fn test_signatures_differing_only_in_parameter_names_are_unifiable() {
        assert!(unifiable(
            "function applyDiscount(userId: string): void",
            "function greet(name: string): void"
        ));
    }

    #[test]
    fn test_signatures_differing_in_a_parameter_type_are_not_unifiable() {
        // 対照は上のテスト。引数名ではなく型を変えている
        assert!(!unifiable(
            "function applyDiscount(userId: string): void",
            "function greet(name: number): void"
        ));
    }

    #[test]
    fn test_signatures_differing_only_in_type_variable_names_are_unifiable() {
        assert!(unifiable(
            "function pickFirst<T>(items: T[]): T | undefined",
            "function head<U>(xs: U[]): U | undefined"
        ));
    }

    #[test]
    fn test_signatures_using_their_type_variables_in_the_same_order_are_unifiable() {
        // 宣言順で付け替えると (%1, %0) と (%0, %1) になって別物になる。
        // どちらも「異なる 2 つの型を取る」形なので単一化できる
        assert!(unifiable(
            "function swap<T, U>(a: U, b: T): void",
            "function pair<A, B>(a: A, b: B): void"
        ));
    }

    #[test]
    fn test_signatures_reusing_one_type_variable_are_not_unifiable_with_two_distinct_ones() {
        // 対照は上のテスト。片方だけ 2 つの引数が同じ型変数を指している
        assert!(!unifiable(
            "function same<T>(a: T, b: T): void",
            "function pair<A, B>(a: A, b: B): void"
        ));
    }

    #[test]
    fn test_a_value_form_signature_is_unifiable_with_the_declaration_form_of_the_same_type() {
        // アロー関数は `const arrow: (a: string) => number`、関数宣言は
        // `function decl(a: string): number` とサーバの返す綴りの形が違う
        assert!(unifiable(
            "const arrow: (value: string) => number",
            "function decl(text: string): number"
        ));
    }

    #[test]
    fn test_a_method_signature_is_not_confused_by_the_prefix_in_front_of_it() {
        // 接頭辞の `(method)` を引数リストと取り違えると、引数が 0 個の別物になる
        assert!(unifiable(
            "(method) Cart.total(items: string): number",
            "function decl(text: string): number"
        ));
    }

    #[test]
    fn test_an_optional_parameter_is_not_unifiable_with_a_required_one() {
        // 省略可の印を落とすと、必ず渡す引数と省ける引数が同じ形になる
        assert!(!unifiable(
            "function opt(value?: string): void",
            "function req(value: string): void"
        ));
    }

    #[test]
    fn test_a_rest_parameter_is_not_unifiable_with_a_plain_array_parameter() {
        assert!(!unifiable(
            "function spread(...values: number[]): void",
            "function listed(values: number[]): void"
        ));
    }

    #[test]
    fn test_signatures_with_a_different_number_of_parameters_are_not_unifiable() {
        assert!(!unifiable(
            "function one(a: string): void",
            "function two(a: string, b: string): void"
        ));
    }

    #[test]
    fn test_a_constrained_type_variable_is_not_unifiable_with_an_unconstrained_one() {
        // 制約を落とすと、任意の型を取れる形と id を持つ型しか取れない形が同じになる
        assert!(!unifiable(
            "function withId<T extends { id: string; }>(a: T): void",
            "function anything<U>(a: U): void"
        ));
    }

    #[test]
    fn test_signatures_with_the_same_constraint_written_differently_are_unifiable() {
        // 制約の中の型変数も付け替える。`<T, U extends T>` の形
        assert!(unifiable(
            "function bounded<T, U extends T>(a: T, b: U): void",
            "function limited<A, B extends A>(a: A, b: B): void"
        ));
    }

    #[test]
    fn test_type_variables_with_different_defaults_are_not_unifiable() {
        // 既定の型を落とすと、型引数を省いて呼んだときに戻り値の型が違う 2 つが
        // 同じ形になる
        assert!(!unifiable(
            "function withText<T = string>(): T",
            "function withCount<U = number>(): U"
        ));
    }

    #[test]
    fn test_type_variables_with_the_same_default_are_unifiable() {
        // 対照は上のテスト。既定の型だけを揃えている
        assert!(unifiable(
            "function withText<T = string>(): T",
            "function alsoText<U = string>(): U"
        ));
    }

    #[test]
    fn test_a_constructor_is_not_unifiable_with_a_function_returning_the_same_type() {
        // コンストラクタも method_definition なのでチャンクになる。呼び出しの仕方を
        // 落とすと、`new` が要る型と要らない型が同じ形になる
        assert!(!unifiable(
            "constructor Result(value: string): Result",
            "function create(value: string): Result"
        ));
    }

    #[test]
    fn test_two_constructors_of_the_same_shape_are_unifiable() {
        // 対照は上のテスト。どちらもコンストラクタなら同じ形になる
        assert!(unifiable(
            "constructor Result(value: string): Result",
            "constructor Wrapper(text: string): Result"
        ));
    }

    #[test]
    fn test_a_construct_signature_in_value_form_is_not_unifiable_with_a_call_signature() {
        // 値形の構築シグネチャ。`new` の有無だけが違う
        assert!(!unifiable(
            "const make: new (value: string) => Result",
            "const call: (value: string) => Result"
        ));
    }

    #[test]
    fn test_a_this_parameter_is_not_unifiable_with_an_ordinary_parameter_of_the_same_type() {
        // `this` は呼び出し時に渡さない引数。名前ごと落とすと、受け取る値が
        // 1 つの関数と 2 つの関数が同じ形になる
        assert!(!unifiable(
            "function bound(this: HTMLElement, value: string): void",
            "function plain(context: HTMLElement, value: string): void"
        ));
    }

    #[test]
    fn test_two_this_parameters_of_the_same_type_are_unifiable() {
        // 対照は上のテスト。`this` どうしなら名前が残っても同じ形になる
        assert!(unifiable(
            "function bound(this: HTMLElement, value: string): void",
            "function alsoBound(this: HTMLElement, text: string): void"
        ));
    }

    #[test]
    fn test_an_escaped_quote_does_not_end_a_string_literal_type() {
        // `\"` で引用符を閉じたことにすると、そこから先が引用符の外になり
        // リテラルの中の空白が畳まれる
        assert!(!unifiable(
            "function spaced(label: \"a\\\"  b\"): void",
            "function single(label: \"a\\\" b\"): void"
        ));
    }

    #[test]
    fn test_a_comma_after_an_escaped_quote_does_not_split_the_parameter_list() {
        // 引用符を早く閉じると、リテラルの中の `,` が引数の区切りに見える
        assert!(unifiable(
            "function labelled(label: \"a\\\", b\", count: number): void",
            "function other(name: \"a\\\", b\", total: number): void"
        ));
    }

    #[test]
    fn test_string_literal_types_differing_only_in_whitespace_are_not_unifiable() {
        // 引用符の中の空白は型の一部。一律に畳むと別の型が同じ形になる
        assert!(!unifiable(
            "function spaced(label: \"a  b\"): void",
            "function single(label: \"a b\"): void"
        ));
    }

    #[test]
    fn test_a_signature_broken_over_lines_reads_the_same_as_one_written_on_a_single_line() {
        // TS のサーバはオブジェクト型リテラルを複数行に展開して返す
        assert!(unifiable(
            "function constrained<T extends {\n    id: string;\n}, U>(a: T, b: U): [T, U]",
            "function inline<A extends { id: string; }, B>(x: A, y: B): [A, B]"
        ));
    }

    #[test]
    fn test_a_comma_inside_a_generic_argument_does_not_split_the_parameter_list() {
        // `Map<string, number>` の中のカンマで切ると、引数が 3 つに見える
        assert!(unifiable(
            "function mapped(lookup: Map<string, number>, key: string): void",
            "function other(table: Map<string, number>, name: string): void"
        ));
    }

    #[test]
    fn test_signatures_differing_inside_a_generic_argument_are_not_unifiable() {
        // 対照は上のテスト。総称型の中身は比べる対象に残る
        assert!(!unifiable(
            "function mapped(lookup: Map<string, number>, key: string): void",
            "function other(table: Map<string, Date>, name: string): void"
        ));
    }

    #[test]
    fn test_signatures_differing_only_in_a_callback_parameter_name_are_unifiable() {
        // 関数型の引数もそれ自身の引数名を持つ。落とさないと、コールバックを取る
        // 関数が名前の違いだけで別物になる
        assert!(unifiable(
            "function retry(onError: (reason: string) => void): void",
            "function repeat(handler: (message: string) => void): void"
        ));
    }

    #[test]
    fn test_an_arrow_inside_a_parameter_type_does_not_close_the_brackets_around_it() {
        // `=>` の `>` を閉じ括弧として数えると、タプルの中のカンマが深さ 0 に見えて
        // 引数を切り損なう
        assert!(unifiable(
            "function paired(pair: [(a: string) => void, number]): void",
            "function other(entry: [(a: string) => void, number]): void"
        ));
    }

    #[test]
    fn test_a_signature_without_a_parameter_list_cannot_be_read() {
        // 型エイリアスなど、関数でないものへの hover はこの形で返る
        assert!(unreadable("type UserId = string"));
    }

    #[test]
    fn test_a_signature_without_a_return_type_cannot_be_read() {
        assert!(unreadable("function decl(a: string)"));
    }

    #[test]
    fn test_a_parameter_without_a_type_annotation_cannot_be_read() {
        // 名前だけの引数からは型を取り出せない。空の型で埋めると、
        // 型注釈の無い引数どうしが「同じ型」として重なる
        assert!(unreadable("function decl(a, b: string): void"));
    }

    #[test]
    fn test_a_signature_without_parameters_is_read_as_an_empty_parameter_list() {
        assert!(unifiable(
            "function none(): number",
            "const value: () => number"
        ));
    }

    #[test]
    fn test_a_signature_without_parameters_is_not_unifiable_with_one_that_takes_a_parameter() {
        // 対照は上のテスト。引数が 0 個であることが形として残る
        assert!(!unifiable(
            "function none(): number",
            "function one(a: string): number"
        ));
    }

    #[test]
    fn test_a_comma_inside_a_string_literal_type_does_not_split_the_parameter_list() {
        assert!(unifiable(
            "function labelled(label: \"a, b\", count: number): void",
            "function other(name: \"a, b\", total: number): void"
        ));
    }

    #[test]
    fn test_a_signature_using_a_type_alias_is_unifiable_with_one_written_out() {
        // hover は `Amount` を展開しないので、解決を差し込まないと
        // `(Amount, number) => Amount` と `(number, number) => number` になる
        let aliased = signature_with(
            "function scaleAmount(amount: Amount, factor: number): Amount",
            &resolving("Amount", "number"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function scaleTotal(total: number, factor: number): number"
        )));
    }

    #[test]
    fn test_a_signature_using_an_unresolved_type_alias_is_not_unifiable_with_one_written_out() {
        // 対照は上のテスト。同じ綴りを解決なしで読む。解決が効いているかを見る
        assert!(!unifiable(
            "function scaleAmount(amount: Amount, factor: number): Amount",
            "function scaleTotal(total: number, factor: number): number"
        ));
    }

    #[test]
    fn test_a_signature_that_is_nothing_but_an_alias_is_read_after_the_alias_is_opened() {
        // 引数リストを持たない綴り。読んだ後に差し込む形では入口に入れない
        let aliased = signature_with(
            "const halveAmount: Scaling",
            &resolving("Scaling", "(amount: number) => number"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("const halveTotal: (total: number) => number"))
        );
    }

    #[test]
    fn test_a_signature_that_is_nothing_but_an_unresolved_alias_cannot_be_read() {
        // 対照は上のテスト。解決が無ければ引数リストが見つからない
        assert!(unreadable("const halveAmount: Scaling"));
    }

    #[test]
    fn test_a_signature_holding_a_spelling_that_does_not_read_as_a_type_cannot_be_read() {
        // 型として読めない綴りの上では、どこが型名かを確かめられない。**綴りのまま比べた
        // 結果を答えにしない**（`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」）
        assert!(unreadable("function broken(x: { id string }): void"));
    }

    #[test]
    fn test_a_signature_holding_the_same_shape_written_correctly_is_read() {
        // 対照は上のテスト。違うのはメンバーの `:` 1 文字だけ
        assert!(!unreadable("function whole(x: { id: string }): void"));
    }

    #[test]
    fn test_a_type_name_inside_a_string_literal_type_is_not_substituted() {
        // 文字列リテラル型の中身は型の一部。差し替えると別の型になる
        let literal = signature_with(
            "function labelled(label: \"Amount\"): void",
            &resolving("Amount", "number"),
        );

        assert!(!literal.is_unifiable_with(&signature("function other(name: \"number\"): void")));
    }

    #[test]
    fn test_a_name_that_only_starts_with_a_resolved_type_name_is_not_substituted() {
        // 部分一致で差し替えると `Amount` が `AmountRate` の中まで書き換える
        let longer = signature_with(
            "function scale(rate: AmountRate): void",
            &resolving("Amount", "number"),
        );

        assert!(!longer.is_unifiable_with(&signature("function other(rate: numberRate): void")));
    }

    #[test]
    fn test_an_opened_alias_keeps_its_precedence_inside_an_array_type() {
        // `Maybe[]` へ `string | undefined` をそのまま差し込むと `string | undefined[]`
        // になり、`(string | undefined)[]` とは別の型を指す
        let aliased = signature_with(
            "function pick(values: Maybe[]): void",
            &resolving("Maybe", "string | undefined"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(items: (string | undefined)[]): void"
        )));
    }

    #[test]
    fn test_an_opened_alias_standing_on_its_own_is_not_wrapped() {
        // 対照は上のテスト。括弧を常に足すと、書き下した綴りと別物になる
        let aliased = signature_with(
            "function pick(value: Maybe): void",
            &resolving("Maybe", "string | undefined"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("function other(item: string | undefined): void"))
        );
    }

    #[test]
    fn test_an_opened_alias_of_a_single_type_is_not_wrapped_inside_an_array_type() {
        // 括弧が要るのは組み合わさった型だけ。`number` を包むと `(number)[]` になり、
        // 書き下した `number[]` と別物になる
        let aliased = signature_with(
            "function pick(values: Amount[]): void",
            &resolving("Amount", "number"),
        );

        assert!(aliased.is_unifiable_with(&signature("function other(items: number[]): void")));
    }

    #[test]
    fn test_an_opened_callable_alias_inside_an_array_type_is_not_read_as_a_function() {
        // `Handler[]` は関数型の配列。包まないと「number の配列を返す関数」になり、
        // **別の型なのに単一化可能と出る**（倒れる向きが偽陽性）
        let aliased = signature_with(
            "function pick(values: Handler[]): void",
            &resolving("Handler", "(value: string) => number"),
        );

        assert!(!aliased.is_unifiable_with(&signature(
            "function other(items: (value: string) => number[]): void"
        )));
    }

    #[test]
    fn test_an_opened_callable_alias_keeps_its_precedence_inside_a_union() {
        // `Handler | null` へ `() => string` をそのまま差し込むと `() => string | null`
        // になり、**共用体を返す関数**という別の型として読める
        let aliased = signature_with(
            "function pick(handler: Handler | null): void",
            &resolving("Handler", "() => string"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(callback: (() => string) | null): void"
        )));
    }

    #[test]
    fn test_an_opened_callable_alias_inside_a_union_is_not_read_as_returning_it() {
        // 対照は上のテスト。括らないほうの読み方と重ならないことを見る（偽陽性の側）
        let aliased = signature_with(
            "function pick(handler: Handler | null): void",
            &resolving("Handler", "() => string"),
        );

        assert!(!aliased.is_unifiable_with(&signature(
            "function other(callback: () => string | null): void"
        )));
    }

    #[test]
    fn test_an_opened_alias_after_a_union_bar_is_wrapped_too() {
        // 括弧が要るかは後ろだけでは決まらない。手前が区切りでなければ同じく要る
        let aliased = signature_with(
            "function pick(handler: null | Handler): void",
            &resolving("Handler", "() => string"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(callback: null | (() => string)): void"
        )));
    }

    #[test]
    fn test_an_opened_alias_inside_a_generic_argument_is_not_wrapped() {
        // 型引数の中は区切りに挟まれているので括弧は要らない。括ると書き下した綴りと
        // 別物になる
        let aliased = signature_with(
            "function mapped(lookup: Map<string, Maybe>): void",
            &resolving("Maybe", "string | undefined"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(table: Map<string, string | undefined>): void"
        )));
    }

    #[test]
    fn test_a_member_name_that_matches_a_resolved_type_name_is_not_substituted() {
        // オブジェクト型のキーは型ではない。差し替えると `{ string: string }` になる
        let aliased = signature_with(
            "function pick(value: { ID: ID }): void",
            &resolving("ID", "string"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("function other(value: { ID: string }): void"))
        );
    }

    #[test]
    fn test_an_optional_member_name_that_matches_a_resolved_type_name_is_not_substituted() {
        // 省略できるメンバーは `?:` で続く。`?` だけを見ると条件型の `?` と区別が付かない
        let aliased = signature_with(
            "function pick(value: { ID?: ID }): void",
            &resolving("ID", "string"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("function other(value: { ID?: string }): void"))
        );
    }

    #[test]
    fn test_a_method_name_that_matches_a_resolved_type_name_is_not_substituted() {
        // メソッド名の後ろは `:` ではなく `(`。名前まで差し替えると
        // `{ string(): string }` になる
        let aliased = signature_with(
            "function pick(value: { ID(): ID }): void",
            &resolving("ID", "string"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("function other(value: { ID(): string }): void"))
        );
    }

    #[test]
    fn test_a_generic_method_name_that_matches_a_resolved_type_name_is_not_substituted() {
        // 総称メソッドの名前の後ろは `<`。型名が `<` を伴うのは総称型のときだけで、
        // そちらは開く対象に入っていない
        let aliased = signature_with(
            "function pick(value: { ID<T>(x: T): ID }): void",
            &resolving("ID", "string"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(value: { ID<T>(x: T): string }): void"
        )));
    }

    #[test]
    fn test_an_opened_alias_after_a_type_operator_keyword_is_wrapped() {
        // `keyof Maybe` へ `string | number` をそのまま差し込むと
        // `keyof string | number` になり、TypeScript は `(keyof string) | number` と読む
        let aliased = signature_with(
            "function pick(key: keyof Maybe): void",
            &resolving("Maybe", "string | number"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(key: keyof (string | number)): void"
        )));
    }

    #[test]
    fn test_an_opened_alias_after_a_type_operator_keyword_is_not_read_as_binding_tighter() {
        // 対照は上のテスト。括らない読み方と重ならないことを見る（偽陽性の側）
        let aliased = signature_with(
            "function pick(key: keyof Maybe): void",
            &resolving("Maybe", "string | number"),
        );

        assert!(!aliased.is_unifiable_with(&signature(
            "function other(key: keyof string | number): void"
        )));
    }

    #[test]
    fn test_an_opened_alias_whose_body_starts_with_a_type_operator_is_wrapped() {
        // `type Keys = keyof string` を `Keys[]` の位置へそのまま差し込むと
        // `keyof string[]` になり、TypeScript は `keyof (string[])` と読む
        let aliased = signature_with(
            "function pick(keys: Keys[]): void",
            &resolving("Keys", "keyof string"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("function other(keys: (keyof string)[]): void"))
        );
    }

    #[test]
    fn test_an_opened_alias_whose_body_starts_with_a_type_operator_is_not_read_as_an_array_of_it() {
        // 対照は上のテスト。括らない読み方と重ならないことを見る（偽陽性の側）
        let aliased = signature_with(
            "function pick(keys: Keys[]): void",
            &resolving("Keys", "keyof string"),
        );

        assert!(
            !aliased.is_unifiable_with(&signature("function other(keys: keyof string[]): void"))
        );
    }

    #[test]
    fn test_an_already_grouped_alias_body_is_not_wrapped_again() {
        // 括弧の中で組み合わさっている綴りは、それ自体が 1 つのまとまり。
        // 二重に括ると書き下した綴りと別物になる
        let aliased = signature_with(
            "function pick(value: Grouped[]): void",
            &resolving("Grouped", "(string | number)"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(value: (string | number)[]): void"
        )));
    }

    #[test]
    fn test_a_signature_using_a_qualified_type_alias_is_unifiable_with_one_written_out() {
        let qualified = signature_with(
            "function scale(amount: money.Amount): void",
            &resolving("money.Amount", "number"),
        );

        assert!(qualified.is_unifiable_with(&signature("function other(a: number): void")));
    }

    #[test]
    fn test_a_signature_using_an_unresolved_qualified_type_alias_is_not_unifiable_with_one_written_out()
     {
        // 対照は上のテスト。同じ綴りを解決なしで読む
        assert!(!unifiable(
            "function scale(amount: money.Amount): void",
            "function other(a: number): void"
        ));
    }

    #[test]
    fn test_a_type_alias_interpolated_into_a_template_literal_type_is_opened() {
        // バッククォートの中でも `${…}` の中は型が書かれる場所
        let interpolated = signature_with(
            "function tagged(value: `${Amount}`): void",
            &resolving("Amount", "number"),
        );

        assert!(
            interpolated.is_unifiable_with(&signature("function other(value: `${number}`): void"))
        );
    }

    #[test]
    fn test_a_word_inside_a_string_literal_type_is_still_not_opened() {
        // 対照は上のテスト。補間の中とリテラルの文字そのものを分ける
        let literal = signature_with(
            "function labelled(label: \"Amount\"): void",
            &resolving("Amount", "number"),
        );

        assert!(!literal.is_unifiable_with(&signature("function other(name: \"number\"): void")));
    }

    #[test]
    fn test_a_type_alias_whose_name_holds_a_combining_mark_is_opened() {
        // 分解された `É`（`E` + U+0301）。識別子を英数字で切ると結合文字のところで切れる
        let decomposed = signature_with(
            "function scale(amount: Ame\u{0301}unt): void",
            &resolving("Ame\u{0301}unt", "number"),
        );

        assert!(decomposed.is_unifiable_with(&signature("function other(a: number): void")));
    }

    #[test]
    fn test_a_type_name_in_the_true_branch_of_a_conditional_type_is_opened() {
        // 後ろに続く `:` は条件型の区切りで、メンバーの印ではない
        let conditional = signature_with(
            "function pick<T>(x: T extends number ? ID : never): void",
            &resolving("ID", "string"),
        );

        assert!(conditional.is_unifiable_with(&signature(
            "function other<U>(y: U extends number ? string : never): void"
        )));
    }

    #[test]
    fn test_a_name_bound_by_infer_is_not_opened() {
        // 外側に同じ綴りのエイリアスがあると、差し替えが `infer string` を作る
        let inferred = signature_with(
            "function unwrap<T>(x: T extends Promise<infer U> ? U : never): void",
            &resolving("U", "string"),
        );

        // 捕まえた名前は型変数の宣言ではないので付け替えの対象に入らない。
        // 綴りをそのまま突き合わせる相手を置く
        assert!(inferred.is_unifiable_with(&signature(
            "function other<A>(y: A extends Promise<infer U> ? U : never): void"
        )));
    }

    #[test]
    fn test_an_alias_on_an_infer_constraint_is_opened() {
        // `infer U extends Amount` の `Amount` は束縛ではなく制約なので開く。
        // 捕まえた `U` は開かない（束縛）
        let constrained = signature_with(
            "function unwrap<T>(x: T extends Promise<infer U extends Amount> ? U : never): void",
            &resolving("Amount", "number"),
        );

        assert!(constrained.is_unifiable_with(&signature(
            "function other<A>(y: A extends Promise<infer U extends number> ? U : never): void"
        )));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_declared_type_name_are_not_unifiable() {
        // `interface` の後ろでは hover が展開を止め、右辺は名前のまま返る。
        // 別々のモジュールがそれぞれの `Local` を宣言していると、綴りだけを見て
        // 差し込んだ結果が重なる（偽陽性）
        let boxed = signature_with(
            "function labelBoxed(value: Boxed): string",
            &resolving("Boxed", "Local"),
        );
        let wrapped = signature_with(
            "function labelWrapped(value: Wrapped): string",
            &resolving("Wrapped", "Local"),
        );

        assert!(!boxed.is_unifiable_with(&wrapped));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_predefined_type_are_unifiable() {
        // 対照は上のテスト。組み込みの型は宣言を辿らずに意味が決まるので、
        // 同じ綴りに開かれたら同じ型を指している
        let boxed = signature_with(
            "function labelBoxed(value: Boxed): string",
            &resolving("Boxed", "number"),
        );
        let wrapped = signature_with(
            "function labelWrapped(value: Wrapped): string",
            &resolving("Wrapped", "number"),
        );

        assert!(boxed.is_unifiable_with(&wrapped));
    }

    #[test]
    fn test_two_aliases_holding_the_same_declared_type_name_inside_are_not_unifiable() {
        // 名前が残るのは右辺全体のときだけではない。`{ x: Local }` の中に 1 つ残っても
        // 同じことが起きるので、綴りの形ではなく名前が残っているかどうかで見る
        let boxed = signature_with(
            "function labelBoxed(value: Boxed): string",
            &resolving("Boxed", "{ x: Local }"),
        );
        let wrapped = signature_with(
            "function labelWrapped(value: Wrapped): string",
            &resolving("Wrapped", "{ x: Local }"),
        );

        assert!(!boxed.is_unifiable_with(&wrapped));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_template_literal_are_not_unifiable() {
        // 補間の中の `Local` は宣言を辿る相手。構文木では `template_type` の下の
        // 型名として出るので、リテラルの文字そのものと分けて数えられる
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "`${Local}`"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "`${Local}`"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_import_query_are_not_unifiable() {
        // 指定子は宣言の場所に依存するのに、**型名のノードを 1 つも残さない**。
        // 名前を数えるだけでは掬えないので、指定子そのものを見て止める
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "typeof import(\"./local\")"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "typeof import(\"./local\")"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_two_aliases_opening_onto_an_import_query_without_a_name_are_not_unifiable() {
        // 対照は上のテスト。指定子が識別子を 1 つも含まない形でも同じく止まる
        // （見ているのは中身ではなく、指定子を書いていること）
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "typeof import(\"./\")"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "typeof import(\"./\")"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_an_alias_opening_onto_a_string_literal_type_is_substituted() {
        // 文字列リテラル型はどこで書かれても同じ型を指す。構文木ではリテラルの中身が
        // 型名のノードにならないので、**引用符を含む綴りごと外す必要が無い**
        let mode = signature_with(
            "function pick(x: Mode): void",
            &resolving("Mode", "\"on\" | \"off\""),
        );

        assert!(mode.is_unifiable_with(&signature("function other(x: \"on\" | \"off\"): void")));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_generic_type_reference_are_not_unifiable() {
        // `Local<string>` の `Local` は宣言を辿る相手。構文木では `generic_type` の下の
        // 型名として出るので、総称メソッドの名前と取り違えずに数えられる
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "Local<string>"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "Local<string>"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_generic_of_predefined_types_are_unifiable() {
        // 対照は上のテスト。総称型そのものを拒んでいるのではなく、**宣言を辿る名前が
        // 残っていること**を拒んでいる
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "{ value: string; }"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "{ value: string; }"),
        );

        assert!(first.is_unifiable_with(&second));
    }

    #[test]
    fn test_an_alias_opening_onto_a_boolean_literal_is_substituted() {
        // `true` / `false` はリテラル型で、宣言を辿らずに意味が決まる。型名として
        // 数えると、書き下した綴りとの比較が止まる
        let enabled = signature_with(
            "function pick(x: Enabled): void",
            &resolving("Enabled", "true"),
        );

        assert!(enabled.is_unifiable_with(&signature("function other(x: true): void")));
    }

    #[test]
    fn test_an_alias_opening_onto_a_declared_type_is_still_not_substituted() {
        // 対照は上のテスト。リテラル型を通したことで、宣言された型名まで通っていないか
        let boxed = signature_with(
            "function pick(x: Boxed): void",
            &resolving("Boxed", "Local"),
        );

        assert!(!boxed.is_unifiable_with(&signature("function other(x: Local): void")));
    }

    #[test]
    fn test_an_alias_naming_only_members_and_predefined_types_is_substituted() {
        // メンバーの名前（後ろが `:`）と引数の名前は、宣言を辿る相手ではない。
        // これを型名と数えると、書き下した綴りとの比較がまるごと止まる
        let shaped = signature_with(
            "function labelShaped(value: Shape): string",
            &resolving("Shape", "{ readonly amount: number; }"),
        );

        assert!(shaped.is_unifiable_with(&signature(
            "function other(value: { readonly amount: number; }): string"
        )));
    }

    #[test]
    fn test_a_type_alias_opened_into_a_generic_argument_is_substituted_there_too() {
        // 総称型の中の型名も比較の対象に残る（`test_signatures_differing_inside_a_
        // generic_argument_are_not_unifiable`）ので、差し替えもそこまで届く必要がある
        let aliased = signature_with(
            "function mapped(lookup: Map<string, Amount>): void",
            &resolving("Amount", "number"),
        );

        assert!(aliased.is_unifiable_with(&signature(
            "function other(table: Map<string, number>): void"
        )));
    }

    #[test]
    fn test_two_signatures_naming_types_declared_in_separate_files_are_not_unifiable() {
        // `interface` は hover が構造を展開しないので、綴りは両側とも `User` になる。
        // **綴りだけを見ると別ドメインの 2 つが単一化可能に出る**（偽陽性）
        //
        // **比べるのは宣言の場所どうしだけ。** 宣言が付かない型名が比較に残ることは
        // 無く、尋ねて辿れなければ `UnopenedTypeName`、尋ねていなければ
        // `UntracedTypeName` として、比較へ来る前に「測れない」になる
        let billing = signature_declaring(
            "function labelUser(value: User): string",
            &[declared("User", "/repo/src/billing/user.ts", 1)],
        );
        let report = signature_declaring(
            "function labelUser(value: User): string",
            &[declared("User", "/repo/src/report/user.ts", 1)],
        );

        assert!(!billing.is_unifiable_with(&report));
    }

    #[test]
    fn test_two_signatures_naming_one_type_declared_in_one_file_are_unifiable() {
        // 対照は上のテスト。**綴りが同じことを拒んでいるのではなく、指している記号が
        // 別なことを拒んでいる。** 輸入して使う側は書かれたファイルが違っても同じ記号
        let declaring = signature_declaring(
            "function labelUser(value: User): string",
            &[declared("User", "/repo/src/billing/user.ts", 1)],
        );
        let importing = signature_declaring(
            "function labelImported(value: User): string",
            &[declared("User", "/repo/src/billing/user.ts", 1)],
        );

        assert!(declaring.is_unifiable_with(&importing));
    }

    #[test]
    fn test_two_signatures_naming_types_declared_at_separate_points_in_one_file_are_not_unifiable()
    {
        // 同じファイルに同じ綴りの宣言が 2 つ置ける（宣言のマージ）。ファイルだけで
        // 記号を決めると、その 2 つが同じものになる
        let first = signature_declaring(
            "function labelUser(value: User): string",
            &[declared("User", "/repo/src/billing/user.ts", 1)],
        );
        let second = signature_declaring(
            "function labelUser(value: User): string",
            &[declared("User", "/repo/src/billing/user.ts", 9)],
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_a_type_name_opened_into_a_predefined_type_does_not_carry_its_declaration() {
        // 差し込みで消えた名前まで持つと、**どちらも `number` に開かれた 2 つが
        // 宣言の場所の違いで別物になる**（エイリアスを開いた意味が消える）
        let billing = signature_tracing(
            "function scaleAmount(amount: Amount): Amount",
            &tracing_one("Amount", "number", "/repo/src/billing/money.ts"),
        );
        let report = signature_tracing(
            "function scaleTotal(total: Amount): Amount",
            &tracing_one("Amount", "number", "/repo/src/report/money.ts"),
        );

        assert!(billing.is_unifiable_with(&report));
    }

    #[test]
    fn test_a_type_name_left_only_in_the_declaration_prefix_does_not_carry_its_declaration() {
        // 対照は上のテスト。**関数の名前は正規化で落ちる**のに、綴り全体を走査すると
        // 型名として数えてしまう（`Amount<T>` の `<` はメソッド名の印ではないため）。
        // 型を書く場所だけを見る形なら、差し込みで消えた `Amount` はどこにも残らない
        let billing = signature_tracing(
            "function Amount<T>(value: Amount): T",
            &tracing_one("Amount", "number", "/repo/src/billing/money.ts"),
        );
        let report = signature_tracing(
            "function Amount<T>(value: Amount): T",
            &tracing_one("Amount", "number", "/repo/src/report/money.ts"),
        );

        assert!(billing.is_unifiable_with(&report));
    }

    #[test]
    fn test_two_signatures_naming_types_in_a_conditional_branch_are_not_unifiable() {
        // 条件型の `:` はメンバーの印ではない。空白を跨いで印を探すと `Local` を
        // メンバーの名前として読み飛ばし、**この Issue が消したかった偽陽性が残る**
        let billing = signature_declaring(
            "function pick<T>(value: T extends string ? Local : number): void",
            &[declared("Local", "/repo/src/billing/local.ts", 1)],
        );
        let report = signature_declaring(
            "function pick<T>(value: T extends string ? Local : number): void",
            &[declared("Local", "/repo/src/report/local.ts", 1)],
        );

        assert!(!billing.is_unifiable_with(&report));
    }

    #[test]
    fn test_a_declaration_of_a_name_the_spelling_does_not_hold_is_not_compared() {
        // 対照は上のテスト。そちらは差し込みで消えた名前で、こちらは最初から
        // 綴りに現れない名前。**尋ねた型名を全部持つ形では、どちらも比較に混じる**
        let holding = signature_declaring(
            "function count(value: string): number",
            &[declared("User", "/repo/src/billing/user.ts", 1)],
        );

        assert!(holding.is_unifiable_with(&signature("function size(text: string): number")));
    }

    #[test]
    fn test_a_callback_taking_an_optional_parameter_is_still_read() {
        // 正規化した関数型は引数名を落とす。名前ごと落として `(?string) => void` と書くと
        // TypeScript の引数リストとして読めず、シグネチャ全体が読めなくなる
        assert!(unifiable(
            "function retry(onError: (reason?: string) => void): void",
            "function repeat(handler: (message?: string) => void): void"
        ));
    }

    #[test]
    fn test_an_optional_callback_parameter_is_not_unifiable_with_a_required_one() {
        // 対照は上のテスト。落とした名前の代わりを置いても、省略可の印は形に残る
        assert!(!unifiable(
            "function retry(onError: (reason?: string) => void): void",
            "function repeat(handler: (message: string) => void): void"
        ));
    }

    #[test]
    fn test_a_callback_taking_a_rest_parameter_is_still_read() {
        // `(...string[]) => void` も引数リストとして読めない綴り
        assert!(unifiable(
            "function retry(onError: (...reasons: string[]) => void): void",
            "function repeat(handler: (...messages: string[]) => void): void"
        ));
    }

    #[test]
    fn test_a_rest_callback_parameter_is_not_unifiable_with_an_array_one() {
        // 対照は上のテスト。可変長の印も形に残る
        assert!(!unifiable(
            "function retry(onError: (...reasons: string[]) => void): void",
            "function repeat(handler: (messages: string[]) => void): void"
        ));
    }

    #[test]
    fn test_a_member_named_like_a_type_variable_is_not_renamed() {
        // 綴りを識別子で歩くと、メンバーの名前まで `%0` に付け替わる。
        // 付け替えの相手は型が書かれる場所だけ
        assert!(unifiable(
            "function pick<T>(value: { T: T }): void",
            "function other<U>(entry: { T: U }): void"
        ));
    }

    #[test]
    fn test_a_member_named_like_a_type_variable_is_still_compared() {
        // 対照は上のテスト。メンバーの名前を付け替えないことと、
        // 名前の違いを見落とすことは別
        assert!(!unifiable(
            "function pick<T>(value: { T: T }): void",
            "function other<U>(entry: { U: U }): void"
        ));
    }

    #[test]
    fn test_a_type_variable_whose_name_holds_a_combining_mark_is_renamed() {
        // 分解された `É`（`E` + U+0301）。識別子を英数字で切ると結合文字のところで切れ、
        // 付け替えの対応が引けなくなる
        assert!(unifiable(
            "function pick<Ame\u{0301}unt>(x: Ame\u{0301}unt): void",
            "function other<U>(a: U): void"
        ));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_builtin_bigint_are_unifiable() {
        // `bigint` は組み込みの型だが、tree-sitter は型名のノードとして返す。
        // 一覧から外すと、書き下した綴りとの比較が止まる
        let boxed = signature_with(
            "function labelBoxed(value: Boxed): string",
            &resolving("Boxed", "bigint"),
        );
        let wrapped = signature_with(
            "function labelWrapped(value: Wrapped): string",
            &resolving("Wrapped", "bigint"),
        );

        assert!(boxed.is_unifiable_with(&wrapped));
    }

    #[test]
    fn test_two_aliases_opening_onto_a_name_shadowed_by_a_nested_binder_are_not_unifiable() {
        // 末尾の `Local` は外で宣言された名前。綴りが束縛と同じというだけで外すと、
        // 宣言を辿る名前が残っていないことになり、別々のモジュールの `Local` が重なる
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "(<Local>() => Local) & Local"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "(<Local>() => Local) & Local"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_a_type_guard_signature_is_read() {
        // 型述語（`value is User`）は関数の戻り値の位置にしか書けない。型 1 つ分として
        // 読もうとすると読めず、シグネチャ全体が読めないほうへ落ちる
        assert!(unifiable(
            "function isUser(value: unknown): value is User",
            "function isMember(value: unknown): value is User"
        ));
    }

    #[test]
    fn test_type_guards_narrowing_to_separate_types_are_not_unifiable() {
        // 対照は上のテスト。述語が絞る型は比べる対象に残る
        assert!(!unifiable(
            "function isUser(value: unknown): value is User",
            "function isAdmin(value: unknown): value is Admin"
        ));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_value_query_are_not_unifiable() {
        // `typeof localValue` の `localValue` は値の名前で、型名のノードにならない。
        // 指す先は書いた人の位置で決まるので、通すと別々のモジュールの綴りが重なる
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "typeof localValue"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "typeof localValue"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_two_aliases_opening_onto_the_same_computed_key_are_not_unifiable() {
        // 計算されたキーは `unique symbol` の値を指す。型名のノードにならないので、
        // 通すと別々のモジュールの `key` を持つ 2 つが重なる
        let first = signature_with(
            "function a(x: First): void",
            &resolving("First", "{ [key]: string }"),
        );
        let second = signature_with(
            "function b(y: Second): void",
            &resolving("Second", "{ [key]: string }"),
        );

        assert!(!first.is_unifiable_with(&second));
    }

    #[test]
    fn test_a_signature_whose_union_is_written_in_the_other_order_is_unifiable() {
        assert!(unifiable(
            "function f(x: string | number): void",
            "function g(x: number | string): void"
        ));
    }

    #[test]
    fn test_a_signature_whose_union_holds_another_member_is_not_unifiable() {
        // 対照。並べ替えても、共用体の中身が違えば重ならない
        assert!(!unifiable(
            "function f(x: string | number): void",
            "function g(x: string | boolean): void"
        ));
    }

    #[test]
    fn test_a_signature_declaring_a_type_variable_with_a_modifier_is_unifiable() {
        assert!(unifiable(
            "function constGeneric<const T>(x: T): T",
            "function otherConst<const U>(x: U): U"
        ));
    }

    #[test]
    fn test_a_signature_whose_type_predicate_names_another_parameter_is_unifiable() {
        assert!(unifiable(
            "function isString(value: unknown): value is string",
            "function isText(input: unknown): input is string"
        ));
    }

    #[test]
    fn test_a_signature_whose_labelled_tuple_uses_other_labels_is_unifiable() {
        assert!(unifiable(
            "function labelledTuple(pair: [left: string, right: number]): void",
            "function otherTuple(pair: [text: string, count: number]): void"
        ));
    }

    #[test]
    fn test_a_signature_whose_nested_callable_type_declares_a_type_variable_is_unifiable() {
        assert!(unifiable(
            "function apply(cb: <T>(value: T) => T): void",
            "function run(fn: <U>(input: U) => U): void"
        ));
    }

    #[test]
    fn test_a_signature_whose_callable_type_is_wrapped_in_parentheses_and_a_union_is_unifiable() {
        assert!(unifiable(
            "function retry(cb: ((reason: string) => void) | null): void",
            "function repeat(handler: ((message: string) => void) | null): void"
        ));
    }

    #[test]
    fn test_a_signature_holding_a_member_named_like_its_type_variable_is_not_unifiable() {
        // プロパティ名まで付け替えると、この 2 つが重なる（倒れる向きが偽陽性）
        assert!(!unifiable(
            "function keyedByT<T>(x: { T: string; value: T }): void",
            "function keyedByU<U>(x: { U: string; value: U }): void"
        ));
    }

    #[test]
    fn test_an_opened_alias_nested_inside_a_union_is_unifiable_with_the_written_out_union() {
        // 開いた綴りは `(string | number) | null`。入れ子のまま持つと書き下した側と重ならない
        let aliased = signature_with(
            "function f(x: Scalar | null): void",
            &resolving("Scalar", "string | number"),
        );

        assert!(
            aliased.is_unifiable_with(&signature("function g(y: string | number | null): void"))
        );
    }

    #[test]
    fn test_rust_alias_is_unifiable_with_its_right_hand_side() {
        let alias = rust_signature(
            "fn charged(value: Amount) -> Amount",
            &TracedTypeNames::default().with_resolved(resolving("Amount", "u64")),
        );
        let raw = rust_signature("fn raw(value: u64) -> u64", &TracedTypeNames::default());
        assert!(alias.is_unifiable_with(&raw));
    }

    #[test]
    fn test_rust_alias_nested_type_positions_are_expanded() {
        let traced = TracedTypeNames::default().with_resolved(resolving("model::Amount", "u64"));
        let alias = rust_signature(
            "fn f(value: &[(model::Amount, u8)]) -> *const model::Amount",
            &traced,
        );
        let raw = rust_signature(
            "fn g(value: &[(u64, u8)]) -> *const u64",
            &TracedTypeNames::default(),
        );
        assert!(alias.is_unifiable_with(&raw));
    }

    #[test]
    fn test_rust_bound_type_parameters_are_not_replaced_by_aliases() {
        let traced = TracedTypeNames::default().with_resolved(resolving("Amount", "u64"));
        let bound = rust_signature("fn f<Amount>(value: Amount) -> Amount", &traced);
        let renamed = rust_signature("fn g<T>(value: T) -> T", &TracedTypeNames::default());
        assert!(bound.is_unifiable_with(&renamed));
    }

    #[test]
    fn test_rust_alias_substrings_and_associated_names_are_not_replaced() {
        let traced =
            declaring_rust(&["Amounts", "Iterator"]).with_resolved(resolving("Amount", "u64"));
        let original = "fn f<T: Iterator<Amount = u8>>(Amount: Amounts) -> Amounts";
        let aliased = rust_signature(original, &traced);
        let raw = rust_signature(original, &declaring_rust(&["Amounts", "Iterator"]));
        assert!(aliased.is_unifiable_with(&raw));
    }

    #[test]
    fn test_rust_different_alias_right_hand_sides_are_not_unifiable() {
        let small = rust_signature(
            "fn f(value: Amount)",
            &TracedTypeNames::default().with_resolved(resolving("Amount", "u8")),
        );
        let large = rust_signature(
            "fn f(value: Amount)",
            &TracedTypeNames::default().with_resolved(resolving("Amount", "u64")),
        );
        assert!(!small.is_unifiable_with(&large));
    }

    #[test]
    fn test_rust_unopenable_alias_is_not_compared_as_a_nominal_type() {
        let traced = declaring_rust(&["Pair"]).with_unopened(vec![UnopenedTypeName::new(
            "Pair".to_owned(),
            UnopenedReason::UnopenableAlias,
        )]);
        assert_eq!(
            rust_normalized_outcome_of(&signature_text("fn f(value: Pair<u8>)"), &traced),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::UnopenableAlias
            }
        );
    }

    /// 標準ライブラリのインタフェースの宣言の場所（sourcekit-lsp が返す形）。
    const SWIFT_INTERFACE: &str =
        "/toolchain/usr/lib/swift/linux/Swift.swiftmodule/x86_64-unknown-linux-gnu.swiftinterface";

    /// Swift の綴りを、型名を渡した記録のとおりに正規化した集合。
    fn swift_signature(text: &str, traced: &TracedTypeNames) -> OverloadSet {
        let TypeSignatureOutcome::Normalized(signature) =
            swift_normalized_outcome_of(&signature_text(text), traced, None)
        else {
            panic!("テストが渡す Swift の綴りは読み取れる: {text}");
        };

        signature
    }

    /// Swift の宣言を辿った記録。型シグネチャにはパスではなく解決済みの答えを渡す。
    fn swift_traced(declarations: Vec<TypeDeclaration>) -> TracedTypeNames {
        swift_traced_with_resolutions(declarations, [])
    }

    fn swift_traced_with_resolutions(
        declarations: Vec<TypeDeclaration>,
        additional: impl IntoIterator<Item = (String, SwiftTypeResolution)>,
    ) -> TracedTypeNames {
        let mut cache = SwiftDeclarationCache::default();
        let resolutions = ResolvedTypes::of_swift(
            declarations
                .iter()
                .map(|declaration| {
                    (
                        declaration.name().to_owned(),
                        cache.declared_resolution_of(declaration.site()),
                    )
                })
                .chain(additional),
        );
        TracedTypeNames::new(declarations, Vec::new()).with_resolved(resolutions)
    }

    /// 標準ライブラリの `Int` / `Optional` / `Void` を辿った記録。
    fn swift_standard() -> TracedTypeNames {
        swift_traced(vec![
            declared("Int", SWIFT_INTERFACE, 10),
            declared("Optional", SWIFT_INTERFACE, 20),
            declared("Void", SWIFT_INTERFACE, 30),
        ])
    }

    #[test]
    fn test_swift_standard_library_sites_are_the_swift_module_interfaces() {
        assert!(is_swift_standard_library_site(&declaration_site(
            SWIFT_INTERFACE,
            1
        )));
        assert!(is_swift_standard_library_site(&declaration_site(
            "/tmp/sourcekit-lsp/GeneratedInterfaces/Swift.swiftinterface",
            1
        )));
        assert!(!is_swift_standard_library_site(&declaration_site(
            "/tmp/sourcekit-lsp/GeneratedInterfaces/SwiftUI.swiftinterface",
            1
        )));
        assert!(!is_swift_standard_library_site(&declaration_site(
            "/repo/Sources/Swift/Optional.swift",
            1
        )));
    }

    #[test]
    fn test_swift_functions_differing_only_in_internal_names_are_unifiable() {
        let traced = swift_standard();

        let first = swift_signature("func total(items xs: Int) -> Int", &traced);
        let second = swift_signature("func sum(items values: Int) -> Int", &traced);

        assert!(first.is_unifiable_with(&second));
    }

    #[test]
    fn test_swift_standard_optional_and_its_sugar_are_unifiable() {
        let traced = swift_standard();

        let sugar = swift_signature("func f(x: Int?) -> Int", &traced);
        let named = swift_signature("func f(x: Optional<Int>) -> Int", &traced);

        assert!(sugar.is_unifiable_with(&named));
    }

    #[test]
    fn test_swift_optional_declared_in_user_code_is_not_the_sugar() {
        // 利用者のモジュールが `Optional` を宣言し直した形。名前だけで省略形と重ねない
        let traced = swift_traced(vec![
            declared("Int", SWIFT_INTERFACE, 10),
            declared("Optional", "/repo/Sources/Shop/Optional.swift", 1),
        ]);

        let sugar = swift_signature("func f(x: Int?) -> Int", &traced);
        let named = swift_signature("func f(x: Optional<Int>) -> Int", &traced);

        assert!(!sugar.is_unifiable_with(&named));
    }

    #[test]
    fn test_swift_same_spelling_declared_in_different_files_is_not_unifiable() {
        let in_shop = swift_traced(vec![declared("Money", "/repo/Sources/Shop/Money.swift", 1)]);
        let in_bank = swift_traced(vec![declared("Money", "/repo/Sources/Bank/Money.swift", 1)]);

        let shop = swift_signature("func f(x: Money)", &in_shop);
        let bank = swift_signature("func f(x: Money)", &in_bank);

        assert!(!shop.is_unifiable_with(&bank));
        assert!(shop.is_unifiable_with(&swift_signature("func g(x: Money)", &in_shop)));
    }

    #[test]
    fn test_swift_unknown_declaration_scope_blocks_only_possible_module_qualifiers() {
        let path = "/repo/Sources/Shop/Missing.swift";
        let traced = swift_traced(vec![
            declared("Shop.Ledger", path, 2),
            declared("Ledger", path, 2),
            declared("Outer.Ledger", path, 2),
            declared("Int", SWIFT_INTERFACE, 10),
        ]);

        let unknown = TypeSignatureOutcome::UnopenedTypeName {
            reason: UnopenedReason::UnknownSwiftDeclarationScope,
        };
        for spelling in ["func f(x: Shop.Ledger)", "func f() -> Shop.Ledger<Int>"] {
            assert_eq!(
                swift_normalized_outcome_of(&signature_text(spelling), &traced, None),
                unknown,
                "{spelling}"
            );
        }
        assert_eq!(
            swift_normalized_outcome_of(
                &signature_text("func f()"),
                &traced,
                Some(&SwiftEnclosingType::new("Shop.Ledger"))
            ),
            unknown
        );
        let plain = swift_signature("func f(x: Ledger)", &traced);
        let member = swift_signature("func f(x: Outer<Int>.Ledger)", &traced);
        assert!(!member.is_unifiable_with(&plain));
    }

    #[test]
    fn test_swift_alias_that_is_not_expanded_is_unmeasurable() {
        let traced = swift_standard().with_unopened(vec![UnopenedTypeName::new(
            "Amount".to_owned(),
            UnopenedReason::UnopenableAlias,
        )]);

        assert_eq!(
            swift_normalized_outcome_of(&signature_text("func f(x: Amount)"), &traced, None),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::UnopenableAlias
            }
        );
    }

    /// `typealias Money = <right>` を、右辺の型名を標準ライブラリの宣言（`line` 行目）まで
    /// 辿ったことにして開き、`Money` を `/repo/Sources/Shop/Money.swift` の宣言とした記録を足す。
    fn swift_with_alias(right: &str, line: usize) -> TracedTypeNames {
        let source = format!("typealias Money = {right}\n");
        let position = SourcePosition::from_preceding_text(
            crate::line_number::LineNumber::new(1).expect("正の行番号"),
            "typealias ",
        );
        let alias = SwiftAliasSource::from_source(&source, position).expect("読める typealias");
        let right_side = SwiftDeclarationCache::default()
            .declared_resolution_of(&declaration_site(SWIFT_INTERFACE, line));
        let opened = alias
            .opened_with(&|_| Some(right_side.clone()))
            .expect("開ける右辺");

        swift_traced_with_resolutions(
            vec![
                declared("Int", SWIFT_INTERFACE, 10),
                declared("Double", SWIFT_INTERFACE, 50),
                declared("Money", "/repo/Sources/Shop/Money.swift", 1),
            ],
            [("Money".to_owned(), SwiftTypeResolution::Opened(opened))],
        )
    }

    #[test]
    fn test_swift_opened_alias_and_its_right_side_are_unifiable() {
        let traced = swift_with_alias("Int", 10);

        let through_alias = swift_signature("func f(x: Money) -> Int", &traced);

        assert!(
            through_alias.is_unifiable_with(&swift_signature("func g(x: Int) -> Int", &traced))
        );
        // 対照: 右辺と別の型とは重ならない
        assert!(
            !through_alias.is_unifiable_with(&swift_signature("func g(x: Double) -> Int", &traced))
        );
    }

    #[test]
    fn test_swift_aliases_opening_to_different_declarations_are_not_unifiable() {
        // 綴り（`Money`）と宣言の場所は同じで、右辺が別の宣言へ開く
        let to_int = swift_signature("func f(x: Money)", &swift_with_alias("Int", 10));
        let to_double = swift_signature("func f(x: Money)", &swift_with_alias("Double", 50));

        assert!(!to_int.is_unifiable_with(&to_double));
    }

    #[test]
    fn test_swift_opened_alias_written_with_type_arguments_is_unopenable() {
        assert_eq!(
            swift_normalized_outcome_of(
                &signature_text("func f(x: Money<Int>)"),
                &swift_with_alias("Int", 10),
                None
            ),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::UnopenableAlias
            }
        );
    }

    #[test]
    fn test_swift_type_name_without_traced_record_is_untraced() {
        assert_eq!(
            swift_normalized_outcome_of(
                &signature_text("func f(x: Money)"),
                &swift_standard(),
                None
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    #[test]
    fn test_swift_self_is_site_dependent() {
        let traced = swift_traced(vec![declared(
            "Wallet",
            "/repo/Sources/Shop/Wallet.swift",
            1,
        )]);

        assert_eq!(
            swift_normalized_outcome_of(
                &signature_text("func copy() -> Self"),
                &traced,
                Some(&SwiftEnclosingType::new("Wallet"))
            ),
            TypeSignatureOutcome::SiteDependentSpelling
        );
    }

    /// 標準ライブラリの記録に、`Array` と、`module` に宣言した `Money` を足した記録。
    fn swift_with_money(module: &str) -> TracedTypeNames {
        swift_traced(vec![
            declared("Int", SWIFT_INTERFACE, 10),
            declared("Array", SWIFT_INTERFACE, 40),
            declared("Money", &format!("/repo/Sources/{module}/Money.swift"), 1),
        ])
    }

    fn selection_member(text: &str) -> TypeSignatureOutcome {
        use crate::lsp::DeclarationSite;
        use crate::test_support::{line, repository_path};

        let path = repository_path("tests/fixtures/swift-lsp/Sources/Shop/Selection.swift");
        let position = SourcePosition::from_preceding_text(line(1), "struct ");
        let site = DeclarationSite::new(&path, position).expect("型の宣言位置");
        let traced = swift_traced(vec![TypeDeclaration::new("Selection".to_owned(), site)]);
        swift_normalized_outcome_of(
            &signature_text(text),
            &traced,
            Some(&SwiftEnclosingType::new("Selection")),
        )
    }

    #[test]
    fn test_swift_initializer_where_clause_binds_the_receivers_parameter() {
        assert_eq!(
            selection_member("init<T>() where Unknown == [T]"),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
        let actual = selection_member("init<T>() where Value == [T]");
        assert!(
            matches!(actual, TypeSignatureOutcome::Normalized(_)),
            "{actual:?}"
        );
    }

    #[test]
    fn test_swift_unsupported_generic_member_is_not_reported_as_an_alias_failure() {
        assert!(matches!(
            selection_member("func f() -> Value.Element"),
            TypeSignatureOutcome::Normalized(_)
        ));
        assert_eq!(
            selection_member("func f<T>() -> Value.Inner<T>"),
            TypeSignatureOutcome::UnreadableSignature
        );
    }

    #[test]
    fn test_swift_untraced_right_side_of_a_receiver_constraint_is_untraced() {
        // 右辺の `Money` はどのファイルの `Money` か綴りでは言えないので、辿った記録が要る
        let enclosing = SwiftEnclosingType::new("Array where Element == Money");
        let without_money = swift_traced(vec![
            declared("Int", SWIFT_INTERFACE, 10),
            declared("Array", SWIFT_INTERFACE, 40),
        ]);

        assert_eq!(
            swift_normalized_outcome_of(
                &signature_text("func total() -> Int"),
                &without_money,
                Some(&enclosing)
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
        assert!(matches!(
            swift_normalized_outcome_of(
                &signature_text("func total() -> Int"),
                &swift_with_money("Shop"),
                Some(&enclosing)
            ),
            TypeSignatureOutcome::Normalized(_)
        ));
    }

    #[test]
    fn test_swift_receiver_constraints_naming_types_of_different_modules_are_not_unifiable() {
        let enclosing = SwiftEnclosingType::new("Array where Element == Money");
        let signature_in = |module: &str| {
            let TypeSignatureOutcome::Normalized(signature) = swift_normalized_outcome_of(
                &signature_text("func total() -> Int"),
                &swift_with_money(module),
                Some(&enclosing),
            ) else {
                panic!("辿った記録が揃っていれば読める");
            };
            signature
        };

        assert!(!signature_in("Shop").is_unifiable_with(&signature_in("Bank")));
        assert!(signature_in("Shop").is_unifiable_with(&signature_in("Shop")));
    }

    #[test]
    fn test_swift_unreadable_spelling_is_unreadable_signature() {
        assert_eq!(
            swift_normalized_outcome_of(
                &signature_text("func f() throws(Failure)"),
                &swift_standard(),
                None
            ),
            TypeSignatureOutcome::UnreadableSignature
        );
    }

    #[test]
    fn test_swift_and_rust_signatures_of_the_same_shape_are_not_unifiable() {
        let swift = swift_signature("func f()", &swift_standard());
        let rust = rust_signature("fn f()", &TracedTypeNames::default());

        assert!(!swift.is_unifiable_with(&rust));
    }

    /// Rust の綴りを、型名を渡した記録のとおりに正規化した集合。
    fn rust_signature(text: &str, traced: &TracedTypeNames) -> OverloadSet {
        let TypeSignatureOutcome::Normalized(signature) =
            rust_normalized_outcome_of(&signature_text(text), traced)
        else {
            panic!("テストが渡す Rust の綴りは読み取れる: {text}");
        };

        signature
    }

    /// 型名をそれぞれ別の行で宣言したことにした記録。
    fn declaring_rust(names: &[&str]) -> TracedTypeNames {
        let declarations = names
            .iter()
            .enumerate()
            .map(|(line, name)| declared(name, "/repo/src/traits.rs", line + 1))
            .collect();

        TracedTypeNames::new(declarations, Vec::new())
    }

    #[test]
    fn test_rust_normalized_outcome_of_parameter_names_only_differing_is_unifiable() {
        let traced = TracedTypeNames::default();
        let first = rust_signature("pub fn first(value: i32) -> i32", &traced);
        let second = rust_signature("pub fn second(amount: i32) -> i32", &traced);

        assert!(first.is_unifiable_with(&second));
    }

    #[test]
    fn test_rust_normalized_outcome_of_different_trait_bounds_is_not_unifiable() {
        // Issue の例。境界を無視すると EXTRACT-CANDIDATE の偽陽性になる
        let traced = declaring_rust(&["Display", "Serialize", "String"]);
        let display = rust_signature(
            "fn process<T>(items: &[T]) -> String\nwhere\n    T: Display,",
            &traced,
        );
        let serialize = rust_signature(
            "fn process<T>(items: &[T]) -> String\nwhere\n    T: Serialize,",
            &traced,
        );

        assert!(!display.is_unifiable_with(&serialize));
    }

    #[test]
    fn test_rust_normalized_outcome_of_inline_and_where_bounds_is_unifiable() {
        let traced = declaring_rust(&["Clone", "Display", "String"]);
        let inline = rust_signature("fn a<T: Display + Clone>(items: &[T]) -> String", &traced);
        let where_clause = rust_signature(
            "fn b<T>(items: &[T]) -> String\nwhere\n    T: Clone + Display,",
            &traced,
        );

        assert!(inline.is_unifiable_with(&where_clause));
    }

    #[test]
    fn test_rust_normalized_outcome_of_same_trait_name_declared_elsewhere_is_not_unifiable() {
        // 別々のモジュールが同じ名前のトレイトを宣言している
        let here = TracedTypeNames::new(
            vec![declared("Render", "/repo/src/billing/render.rs", 1)],
            Vec::new(),
        );
        let there = TracedTypeNames::new(
            vec![declared("Render", "/repo/src/inventory/render.rs", 1)],
            Vec::new(),
        );
        let text = "fn a<T>(item: T)\nwhere\n    T: Render,";

        assert!(!rust_signature(text, &here).is_unifiable_with(&rust_signature(text, &there)));
    }

    #[test]
    fn test_rust_normalized_outcome_of_untraced_trait_name_is_unmeasurable() {
        let outcome = rust_normalized_outcome_of(
            &signature_text("fn a<T>(item: T)\nwhere\n    T: Display,"),
            &TracedTypeNames::default(),
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    #[test]
    fn test_rust_normalized_outcome_of_receiver_is_site_dependent() {
        let outcome = rust_normalized_outcome_of(
            &signature_text("pub fn m(&self, v: u8) -> usize"),
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::SiteDependentSpelling);
    }

    #[test]
    fn test_rust_normalized_outcome_of_unopened_type_name_is_unopened() {
        let traced = TracedTypeNames::new(
            Vec::new(),
            vec![unopened("Display", UnopenedReason::NoDeclarationSite)],
        );
        let outcome = rust_normalized_outcome_of(
            &signature_text("fn a<T>(item: T)\nwhere\n    T: Display,"),
            &traced,
        );

        assert_eq!(
            outcome,
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoDeclarationSite
            }
        );
    }

    #[test]
    fn test_rust_normalized_outcome_of_const_generics_is_unreadable() {
        let outcome = rust_normalized_outcome_of(
            &signature_text("pub fn h<const N: usize>(x: [u8; {const}]) -> (i32, u8)"),
            &TracedTypeNames::default(),
        );

        assert_eq!(outcome, TypeSignatureOutcome::UnreadableSignature);
    }

    /// Java の綴りを、型名を渡した記録のとおりに正規化した集合。static メソッドとして読む。
    fn java_signature(text: &str, traced: &TracedTypeNames) -> OverloadSet {
        let enclosing = JavaEnclosingType::new("Total", true);
        let TypeSignatureOutcome::Normalized(set) =
            java_normalized_outcome_of(&signature_text(text), traced, Some(&enclosing))
        else {
            panic!("テストが渡す Java の綴りは読み取れる: {text}");
        };
        set
    }

    /// `Priced` と `Named` を `shop` に宣言した記録。
    fn java_shop() -> TracedTypeNames {
        TracedTypeNames::new(
            vec![
                declared("Priced", "/repo/src/main/java/shop/Priced.java", 3),
                declared("Named", "/repo/src/main/java/shop/Named.java", 3),
            ],
            Vec::new(),
        )
    }

    #[test]
    fn test_java_methods_differing_only_in_names_are_unifiable() {
        let traced = java_shop();

        assert!(
            java_signature("<T extends Priced> T shop.Total.cheaper(T a, T b)", &traced)
                .is_unifiable_with(&java_signature(
                    "<U extends Priced> U shop.Total.lower(U left, U right)",
                    &traced
                ))
        );
    }

    #[test]
    fn test_java_type_parameters_with_different_bounds_are_not_unifiable() {
        let traced = java_shop();

        assert!(
            !java_signature("<T extends Priced> T shop.Total.cheaper(T a, T b)", &traced)
                .is_unifiable_with(&java_signature(
                    "<T extends Named> T shop.Total.cheaper(T a, T b)",
                    &traced
                ))
        );
    }

    #[test]
    fn test_java_same_spelling_declared_in_different_files_is_not_unifiable() {
        let in_shop = TracedTypeNames::new(
            vec![declared("Money", "/repo/src/main/java/shop/Money.java", 3)],
            Vec::new(),
        );
        let in_bank = TracedTypeNames::new(
            vec![declared("Money", "/repo/src/main/java/bank/Money.java", 3)],
            Vec::new(),
        );

        let shop = java_signature("int shop.Total.f(Money x)", &in_shop);
        assert!(!shop.is_unifiable_with(&java_signature("int shop.Total.f(Money x)", &in_bank)));
        assert!(shop.is_unifiable_with(&java_signature("int shop.Total.g(Money y)", &in_shop)));
    }

    #[test]
    fn test_java_type_name_without_declaration_site_is_unopened_with_the_java_reason() {
        let traced = TracedTypeNames::new(
            Vec::new(),
            vec![unopened("Missing", UnopenedReason::NoJavaDefinitionSite)],
        );

        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.total(Missing items, double discount)"),
                &traced,
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::UnopenedTypeName {
                reason: UnopenedReason::NoJavaDefinitionSite
            }
        );
    }

    #[test]
    fn test_java_type_name_without_traced_record_is_untraced() {
        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.f(Money x)"),
                &TracedTypeNames::default(),
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    #[test]
    fn test_java_instance_method_needs_the_enclosing_type_traced() {
        // レシーバの `Total` は綴りに出ないが、比較に残るので辿った記録が要る
        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.f(int x)"),
                &TracedTypeNames::default(),
                Some(&JavaEnclosingType::new("Total", false))
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::NoTracedRecord
            }
        );
    }

    /// 書いた名前を、jdtls の hover が返した完全修飾名で同定した記録。
    fn qualified(name: &str, qualified_name: &str) -> QualifiedTypeName {
        let Some(qualified_name) = JavaQualifiedTypeName::from_hover(qualified_name, name) else {
            panic!("テストが渡す完全修飾名は読める: {qualified_name}");
        };
        QualifiedTypeName::new(name.to_owned(), qualified_name)
    }

    fn java_qualified(declarations: Vec<QualifiedTypeName>) -> TracedTypeNames {
        TracedTypeNames::default().with_qualified(declarations)
    }

    #[test]
    fn test_java_methods_taking_the_same_jdk_types_are_unifiable() {
        let traced = java_qualified(vec![
            qualified("List", "java.util.List"),
            qualified("Integer", "java.lang.Integer"),
            qualified("String", "java.lang.String"),
        ]);

        assert!(
            java_signature(
                "int shop.Total.count(List<Integer> items, String label)",
                &traced
            )
            .is_unifiable_with(&java_signature(
                "int shop.Total.tally(List<Integer> values, String name)",
                &traced
            ))
        );
    }

    #[test]
    fn test_java_same_simple_name_from_different_packages_is_not_unifiable() {
        let util = java_qualified(vec![qualified("List", "java.util.List")]);
        let awt = java_qualified(vec![qualified("List", "java.awt.List")]);

        let sized = java_signature("int shop.Total.sized(List items)", &util);
        assert!(
            !sized.is_unifiable_with(&java_signature("int shop.Total.sized(List items)", &awt))
        );
        assert!(sized.is_unifiable_with(&java_signature("int shop.Total.width(List rows)", &util)));
    }

    #[test]
    fn test_java_qualified_name_and_declaration_site_are_not_unifiable() {
        // 利用者が `java.util` 以外に宣言した `List` と、JDK の `List`
        let declared_list = TracedTypeNames::new(
            vec![declared("List", "/repo/src/main/java/shop/List.java", 3)],
            Vec::new(),
        );
        let jdk_list = java_qualified(vec![qualified("List", "java.util.List")]);

        assert!(
            !java_signature("int shop.Total.sized(List items)", &declared_list).is_unifiable_with(
                &java_signature("int shop.Total.sized(List items)", &jdk_list)
            )
        );
    }

    #[test]
    fn test_java_qualified_name_absent_from_the_spelling_does_not_count() {
        // 比較に残らない名前の同定は、答えを変えない
        let with_set = java_qualified(vec![
            qualified("List", "java.util.List"),
            qualified("Set", "java.util.Set"),
        ]);
        let without_set = java_qualified(vec![qualified("List", "java.util.List")]);

        assert!(
            java_signature("int shop.Total.sized(List items)", &with_set).is_unifiable_with(
                &java_signature("int shop.Total.sized(List items)", &without_set)
            )
        );
    }

    #[test]
    fn test_java_qualified_name_is_traced() {
        assert!(matches!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.sized(List items)"),
                &java_qualified(vec![qualified("List", "java.util.List")]),
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::Normalized(_)
        ));
    }

    #[test]
    fn test_java_simple_name_shared_with_a_name_written_qualified_is_ambiguous() {
        // jdtls はメソッドの綴りの型名を単純名で返す（`java.sql.Date` も `Date`）。
        // 綴りで引くと、単純名で書いた `java.util.Date` の同定が両方の出現に乗る
        let traced = java_qualified(vec![
            qualified("Date", "java.util.Date"),
            qualified("java.sql.Date", "java.sql.Date"),
        ]);

        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.between(Date from, Date to)"),
                &traced,
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::AmbiguousSimpleName
            }
        );
    }

    #[test]
    fn test_java_simple_name_shared_with_a_declaration_written_qualified_is_ambiguous() {
        // 宣言の場所で辿った利用者の型も、hover の綴りでは同じ単純名になる
        let traced = TracedTypeNames::new(
            vec![
                declared("Money", "/repo/src/main/java/shop/Money.java", 3),
                declared("bank.Money", "/repo/src/main/java/bank/Money.java", 3),
            ],
            Vec::new(),
        );

        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.f(Money a, Money b)"),
                &traced,
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::AmbiguousSimpleName
            }
        );
    }

    #[test]
    fn test_java_simple_name_shared_with_an_unopened_name_written_qualified_is_ambiguous() {
        // 開けなかった `java.sql.Date` の出現にも、`Date` の同定が乗りうる
        let traced = java_qualified(vec![qualified("Date", "java.util.Date")]).with_unopened(vec![
            unopened("java.sql.Date", UnopenedReason::NoJavaDefinitionSite),
        ]);

        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.between(Date from, Date to)"),
                &traced,
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::UntracedTypeName {
                reason: UntracedReason::AmbiguousSimpleName
            }
        );
    }

    #[test]
    fn test_java_type_written_with_its_package_is_compared_by_its_simple_spelling() {
        // jdtls はメソッドの綴りで `java.util.List` と書いた型も `List` と綴る。記録の名前は
        // 書いた綴りなので、完全一致で引くと測れない側へ落ちる
        let written_qualified = java_qualified(vec![qualified("java.util.List", "java.util.List")]);
        let written_simple = java_qualified(vec![qualified("List", "java.util.List")]);

        assert!(
            java_signature("int shop.Total.sized(List items)", &written_qualified)
                .is_unifiable_with(&java_signature(
                    "int shop.Total.sized(List items)",
                    &written_simple
                ))
        );
    }

    #[test]
    fn test_java_same_type_written_simple_and_qualified_is_compared() {
        // 同じ型を `List` と `java.util.List` で書き分けても、指す先は 1 つ
        let both = java_qualified(vec![
            qualified("List", "java.util.List"),
            qualified("java.util.List", "java.util.List"),
        ]);
        let simple = java_qualified(vec![qualified("List", "java.util.List")]);

        assert!(
            java_signature("int shop.Total.merged(List a, List b)", &both).is_unifiable_with(
                &java_signature("int shop.Total.merged(List x, List y)", &simple)
            )
        );
    }

    #[test]
    fn test_java_nested_type_written_with_its_outer_type_is_traced() {
        // `Outer.Inner` と書いた型も、hover の綴りでは `Inner`
        let outer_inner = TracedTypeNames::new(
            vec![declared(
                "Outer.Inner",
                "/repo/src/main/java/shop/Outer.java",
                5,
            )],
            Vec::new(),
        );
        let inner = TracedTypeNames::new(
            vec![declared("Inner", "/repo/src/main/java/shop/Outer.java", 5)],
            Vec::new(),
        );

        assert!(
            java_signature("int shop.Total.f(Inner x)", &outer_inner)
                .is_unifiable_with(&java_signature("int shop.Total.f(Inner y)", &inner))
        );
    }

    #[test]
    fn test_java_member_without_named_enclosing_type_has_no_signature_reader() {
        // 匿名クラスのメソッド。綴りは読める形でも、レシーバを綴れない
        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.f(int x)"),
                &TracedTypeNames::default(),
                None
            ),
            TypeSignatureOutcome::NoSignatureReader
        );
    }

    #[test]
    fn test_java_unreadable_spelling_is_unreadable_signature() {
        assert_eq!(
            java_normalized_outcome_of(
                &signature_text("int shop.Total.f"),
                &TracedTypeNames::default(),
                Some(&JavaEnclosingType::new("Total", true))
            ),
            TypeSignatureOutcome::UnreadableSignature
        );
    }
}
