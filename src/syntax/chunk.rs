//! 比較の単位（チャンク）と、ソースからの切り出し。
//!
//! 範囲は tree-sitter の構文木から採る（`docs/dryguard-plan.md`「Stage 1: 候補抽出」）。
//! **どのノードがチャンクかという語彙をここが持つ**。木を歩く手順そのものは
//! `syntax::tree` にある。
//!
//! 切り出しを `extract_*` と呼ばないのは、このツールの語彙では `extract` が
//! `EXTRACT-CANDIDATE`（共通化してよい）の意味で埋まっているため
//! (rules/naming.md「このツールの語彙を固定する」)。

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use crate::line_number::LineNumber;
use crate::location::Location;
use crate::source_position::SourcePosition;
use crate::syntax::import::{ImportSet, ImportsUnavailable};
use crate::syntax::java_callable::{self, JavaEnclosingType};
use crate::syntax::leaf_divergence::ChunkLeaves;
use crate::syntax::line_range::LineRange;
use crate::syntax::rust_callable;
use crate::syntax::swift_callable::{self, SwiftEnclosingType};
use crate::syntax::token::TokenSequence;
use crate::syntax::tree::{
    Grammar, SyntaxTree, source_position_of, transparent_wrappers_of, unwrapped_parent_of,
};
use crate::syntax::type_reference::{
    TypeReference, constructed_class_of, constructed_class_references_of, type_references_of,
};

/// 比較の単位。関数・メソッド 1 つ分のソースと、それがどこにあったか。
///
/// 正規化トークン列は切り出しと同じ構文木から採る。**チャンクのソース文字列を
/// 読み直す形にはできない**（`total(): number { .. }` のようなメソッドは、
/// 単体ではトップレベルの構文にならない）。
///
/// 依存先の集合だけはチャンクの範囲ではなく**ファイル全体**から採る。
/// import は関数の外に書かれるので、範囲を関数に合わせると必ず空になる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    path: PathBuf,
    grammar: Grammar,
    lines: LineRange,
    name_position: Option<SourcePosition>,
    annotated: AnnotatedPositions,
    overload_declarations: Vec<OverloadDeclaration>,
    type_references: Vec<TypeReference>,
    rust_impl_header: Option<String>,
    swift_enclosing_type: Option<SwiftEnclosingType>,
    java_enclosing_type: Option<JavaEnclosingType>,
    source: String,
    tokens: Option<TokenSequence>,
    leaves: ChunkLeaves,
    imports: Result<ImportSet, ImportsUnavailable>,
}

/// ソースが**その位置**に型注釈を書いたか（`rules/naming.md` の `type annotation`）。
///
/// **省かれていれば、hover の綴りのその位置に現れる型名は尋ねる位置を持たない。**
/// TypeScript が推論した綴りなので、構文木のどこにもその名前が無い
/// （`syntax::type_reference`）。**綴りが一致しただけのものを「重なる」と答えない**ため、
/// `semantics` はその出現を「そもそも尋ねていない」に数える
/// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeAnnotation {
    /// ソースに書かれている。
    Written,
    /// 省かれている。
    Omitted,
}

/// そのチャンクの宣言が、**注釈を省ける位置**それぞれに型注釈を書いたか
/// （`rules/naming.md` の `annotatable position`）。
///
/// 省ける位置は値の型 1 つと、**引数ごとに 1 つ**。既定値つきの引数は注釈を省けるので、
/// チャンクにつき 1 つでは表せない（`function echo(received = buildLocal()): Receipt` は
/// 戻り値を注釈していても、引数の `Receipt` は推論された綴り）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnotatedPositions {
    /// **どの位置の綴りもソースに書かれている。**
    ///
    /// 構文木から来るのは、外側に書かれた型が綴り全体を決める形
    /// （`const handler: Handler = (x) => x`）と、型をすべて書く言語（Java）のチャンク。
    ///
    /// **TypeScript では [`AnnotatedPositions::Declared`] で表さない。** hover が綴るのは注釈の型
    /// （`Handler`）なので、**ソースの引数の数と綴りの引数の数が揃うとは限らず**
    /// （2 引数の関数型を 1 引数のアローに注釈できる）、引数ごとの並びを作れない。
    AllWritten,
    /// このチャンクの宣言が、位置ごとに書いたか。
    Declared {
        /// 値の型の注釈（`rules/naming.md` の `value type annotation`）。
        value_type: TypeAnnotation,
        /// 引数ごとの注釈。**ソースに書かれた順**で、綴りの側と添字で対応させる。
        parameters: Vec<TypeAnnotation>,
    },
}

/// そのチャンクのオーバーロード宣言 1 つ分の、hover を向ける先。
///
/// **位置と注釈の有無を組で持つ。** hover は宣言 1 つずつに尋ねるので
/// （`semantics::type_signature`）、注釈の有無も宣言ごとに答えが違う。
/// 別々の並びで持つと、**ある宣言の位置に別の宣言の注釈の有無を合わせた**まま
/// 尋ねられてしまう (`rules/coding.md`「不正な状態を型で表現できなくする」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadDeclaration {
    name_position: SourcePosition,
    annotated: AnnotatedPositions,
}

impl OverloadDeclaration {
    /// その宣言の名前が置かれている位置。hover を向ける先。
    pub fn name_position(&self) -> SourcePosition {
        self.name_position
    }

    /// その宣言が、注釈を省ける位置それぞれに注釈を書いたか。
    pub fn annotated_positions(&self) -> &AnnotatedPositions {
        &self.annotated
    }
}

impl Chunk {
    /// 指定位置を含む関数を、構文木から切り出す。
    ///
    /// `location` は切り出したい位置、`tree` はそのファイルの構文木。
    /// 入れ子になっている場合は、指定位置を含む**もっとも内側**の関数を返す。
    ///
    /// # Errors
    ///
    /// 指定行がソースの行数を超えている / 指定行を含む関数が無い /
    /// 指定行を含む関数に構文エラーがあるとき。
    pub fn find_enclosing(
        location: &Location,
        tree: &SyntaxTree<'_>,
    ) -> Result<Self, ChunkingError> {
        let total_lines = tree.source().lines().count();
        if location.line().get() > total_lines {
            return Err(ChunkingError::LineBeyondSource { total_lines });
        }

        let enclosing = innermost_chunk_node(tree, location.line())
            .ok_or(ChunkingError::NoEnclosingFunction)?;
        let lines = line_range_of(enclosing);

        // 木全体ではなくこのノードの部分木だけを見る。関係のない場所の構文エラーで
        // 切り出しを止めると、壊れている 1 関数がファイル全体を巻き込む
        if enclosing.has_error() {
            return Err(ChunkingError::UnparsableFunction {
                start: lines.start(),
            });
        }

        Ok(Self::from_node(
            enclosing,
            location.path(),
            tree.source(),
            tree.grammar(),
            ImportSet::from_tree(tree, location.path()),
        ))
    }

    /// チャンクのノードから組み立てる。
    ///
    /// `node` は [`is_chunk_node`] に当たるノード、`path` は切り出したチャンクに持たせる位置、
    /// `source` はそのノードを含むファイル全体のソース、`imports` はそのファイルの依存先。
    ///
    /// **持つ値をすべてこの 1 つのノードから採る。** 呼び出し側に組み立てさせると、
    /// `lines` と `source` と `tokens` が食い違ったチャンクを作れてしまう
    /// (rules/coding.md「不正な状態を型で表現できなくする」)。
    fn from_node(
        node: Node<'_>,
        path: &Path,
        source: &str,
        grammar: Grammar,
        imports: Result<ImportSet, ImportsUnavailable>,
    ) -> Self {
        let lines = line_range_of(node);

        Self {
            path: path.to_path_buf(),
            grammar,
            lines,
            name_position: chunk_name_node_of(node, grammar)
                .and_then(|name| source_position_of(name, source)),
            annotated: match grammar {
                Grammar::TypeScript | Grammar::Tsx => annotated_positions_of(node, source),
                // 引数・戻り値の型は必ず書かれる（`var` はローカル変数だけ）。
                // Why not（位置ごとに `Written` を並べる）: 引数の数をソースで数えることになり、
                // hover の綴りと揃うか（receiver parameter `Foo this` など）は jdtls で未実測
                Grammar::Java => AnnotatedPositions::AllWritten,
                Grammar::Rust => AnnotatedPositions::Declared {
                    value_type: TypeAnnotation::Omitted,
                    parameters: Vec::new(),
                },
                Grammar::Swift => swift_annotated_positions_of(node),
            },
            overload_declarations: match grammar {
                Grammar::TypeScript | Grammar::Tsx => overload_declarations_of(node, source),
                Grammar::Rust | Grammar::Java | Grammar::Swift => Vec::new(),
            },
            type_references: match grammar {
                Grammar::TypeScript | Grammar::Tsx => chunk_type_references_of(node, source),
                Grammar::Rust => rust_callable::type_references_of(node, source),
                Grammar::Swift => swift_type_references_of(node, source),
                Grammar::Java => java_callable::type_references_of(node, source),
            },
            rust_impl_header: match grammar {
                Grammar::Rust => rust_callable::impl_header_of(node, source),
                Grammar::TypeScript | Grammar::Tsx | Grammar::Java | Grammar::Swift => None,
            },
            swift_enclosing_type: match grammar {
                Grammar::Swift => swift_callable::enclosing_type_of(node, source),
                Grammar::TypeScript | Grammar::Tsx | Grammar::Rust | Grammar::Java => None,
            },
            java_enclosing_type: match grammar {
                Grammar::Java => java_callable::enclosing_type_of(node, source),
                Grammar::TypeScript | Grammar::Tsx | Grammar::Rust | Grammar::Swift => None,
            },
            source: source_of_lines(source, lines),
            tokens: TokenSequence::from_node(node),
            leaves: ChunkLeaves::from_node(
                node,
                chunk_name_node_of(node, grammar),
                source,
                grammar,
            ),
            imports,
        }
    }

    /// Swift のメンバーを直接囲む型（`extension` を含む）の、型と `where` 節の綴り。
    /// それ以外は `None`。
    ///
    /// **hover の綴りに出ない型を運ぶ。** sourcekit-lsp はメソッドのレシーバも、`init` が
    /// 初期化する型も、囲む `extension` の `where` も綴らない（`init(base: Int)`）。
    /// 型名の位置は [`Chunk::type_references`] に入れてあり、ここは綴りに足す型と制約だけを持つ。
    ///
    /// **Why not（`type_references` の先頭に置いて区別する）**: 並びに意味を持たせると、
    /// 集める順を変えたときに黙ってレシーバを取り違える。
    pub(crate) fn swift_enclosing_type(&self) -> Option<&SwiftEnclosingType> {
        self.swift_enclosing_type.as_ref()
    }

    /// Java のメンバーを直接囲む型の名前と、そのメンバーが static か。それ以外と、
    /// 囲む型を名前で言えない Java のメンバー（匿名クラス・enum 定数の本体）は `None`。
    ///
    /// **hover の綴りに出ないことを運ぶ。** jdtls は `static` を綴らないので、
    /// インスタンスメソッドのレシーバを綴りだけでは決められない（`syntax::java_callable`）。
    /// 型名の位置は [`Chunk::type_references`] に入れてある。
    pub(crate) fn java_enclosing_type(&self) -> Option<&JavaEnclosingType> {
        self.java_enclosing_type.as_ref()
    }

    /// Rust メソッドが直接所属する impl のヘッダー。それ以外は `None`。
    pub fn rust_impl_header(&self) -> Option<&str> {
        self.rust_impl_header.as_deref()
    }

    /// 切り出し元のファイルパス。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 切り出し元の grammar。異なる言語のチャンクを比較しないために使う。
    pub fn grammar(&self) -> Grammar {
        self.grammar
    }

    /// 切り出した行範囲。
    pub fn lines(&self) -> LineRange {
        self.lines
    }

    /// このチャンクの名前が置かれている位置。名前が無ければ `None`。
    ///
    /// 位置を指す問い合わせ（`semantics` が送る hover）を、どこへ向けるかを決める値。
    ///
    /// `None` は「無名なので聞けない」。**チャンクの先頭位置で代用しない**のは、
    /// そこを指した問い合わせが答えなかったのか、答えた結果が空だったのかを
    /// 後段が区別できなくなるため (rules/architecture.md
    /// 「取れなかったシグナルを既定値で埋めない」)。
    pub fn name_position(&self) -> Option<SourcePosition> {
        self.name_position
    }

    /// このチャンクの宣言が、**注釈を省ける位置**それぞれに注釈を書いたか
    /// (`rules/naming.md` の `annotatable position`)。
    ///
    /// 省ける位置は値の型と、**引数ごと**。省かれていれば hover はそこに**推論した型**を
    /// 綴るので、その綴りに現れる型名を指して尋ねる位置が無い
    /// (`rules/architecture.md`「どこまでを「取れなかった」に数えるか」)。
    pub fn annotated_positions(&self) -> &AnnotatedPositions {
        &self.annotated
    }

    /// このチャンクのオーバーロード宣言。ソースに書かれた順。
    ///
    /// オーバーロードされていなければ空。**hover は宣言の位置を指すとその 1 本を返す**
    /// （typescript-language-server 6.0.0 で実測）ので、集合を揃えるのに要るのは
    /// この位置だけで、問い合わせの種別は増えない。
    ///
    /// **並びをそのまま持つ。** TypeScript のオーバーロード解決は書かれた順に
    /// 突き合わせるので、並べ替えると別の型になる。
    pub fn overload_declarations(&self) -> &[OverloadDeclaration] {
        &self.overload_declarations
    }

    /// このチャンクのシグネチャに書かれた型名。1 つも書かれていなければ空。
    ///
    /// **オーバーロード宣言に書かれた型名も入る。** 集合として比べる以上、宣言にだけ
    /// 現れる型名（`function f(a: Amount): Amount;` の `Amount`）を解決しないと、
    /// 開かれないエイリアスが比較に残る綴りへ現れる
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    ///
    /// **解決前の綴りと位置だけ**を持つ。その名前が何を指しているかを尋ねるのは
    /// `semantics` の担当で、ここが決めるのはどこを指して尋ねればよいかまで。
    ///
    /// 空を `None` にしないのは、**集められなかったという状態が無い**ため。
    /// キーワードの型だけで書かれたシグネチャでは、書かれていないことが空で表される。
    ///
    /// **Rust ではシグネチャを読めなかったときも空**（`rust_callable::type_references_of`）。
    /// 比較に残る型名は記録が無いまま「尋ねていない」に倒れるので、空を「書かれていない」と
    /// 読んで綴りのまま比べる経路は無い。
    pub fn type_references(&self) -> &[TypeReference] {
        &self.type_references
    }

    /// 切り出したソース。行の区切りは改行 1 文字。
    pub fn source(&self) -> &str {
        &self.source
    }

    /// このチャンクを正規化したトークン列。
    ///
    /// トークンが 1 つも取れなかったときは `None`。空の列を返さないのは、後段が
    /// 「並びが食い違っている」と「材料が無い」を区別できるようにするため
    /// (rules/architecture.md「取れなかったシグナルを既定値で埋めない」)。
    pub fn tokens(&self) -> Option<&TokenSequence> {
        self.tokens.as_ref()
    }

    /// このチャンクの正規化トークンと、正規化で捨てた葉の綴り。
    ///
    /// 位置が揃う 2 つのチャンクで、同じ位置の名前・リテラルが違うかを突き合わせるのに使う
    /// (`syntax::leaf_divergence`)。
    pub fn leaves(&self) -> &ChunkLeaves {
        &self.leaves
    }

    /// 比べるには小さすぎるか（`undersized chunk`）。`scan` はこれを候補列挙に入れない。
    ///
    /// トークン列が無いチャンクは `false`。**長さを測る材料が無い**ので小さいとは言えず、
    /// 候補列挙へ回して構造類似度の「測れない」に任せる。関数のノードは少なくとも
    /// キーワードのトークンを持つので、切り出したチャンクでこの枝に入ることは今は無い。
    pub fn is_undersized(&self) -> bool {
        self.tokens
            .as_ref()
            .is_some_and(|tokens| !tokens.is_long_enough_to_compare())
    }

    /// このチャンクがあるファイルの、依存先の集合。
    ///
    /// # Errors
    ///
    /// 集合を作れなかったときは、その理由（[`ImportsUnavailable`]）。空の集合を
    /// 返さないのは、後段が「依存先が食い違っている」と「材料が無い」を区別できる
    /// ようにするため (rules/architecture.md「取れなかったシグナルを既定値で埋めない」)。
    pub fn imports(&self) -> Result<&ImportSet, ImportsUnavailable> {
        self.imports.as_ref().map_err(|cause| *cause)
    }
}

/// 1 ファイルから切り出したチャンクと、構文エラーで切り出せなかった関数。
///
/// 切り出せなかった関数を捨てずに残すのは、スキャンの結果を読む側が
/// 「比べた上で似ていなかった」と「そもそも比べていない」を区別できるようにするため
/// (rules/architecture.md「取れなかったシグナルを既定値で埋めない」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChunks {
    chunks: Vec<Chunk>,
    unparsable_starts: Vec<LineNumber>,
    excluded_test_function_count: usize,
}

/// `test function`（Rust のテスト属性付き関数・Java のテスト注釈付きメソッド・TypeScript の
/// テストコールバック・Swift の `@Test` と XCTest のメソッド）をチャンクにするか。
///
/// **外す既定を持たない。** 既定は入口（`scan` の `--include-tests`）が決め、
/// `compare` は位置を名指ししているので外さない（[`Chunk::find_enclosing`] は見ない）。
///
/// TypeScript は呼び出しの綴りで見分ける（`is_typescript_test_callback`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestFunctions {
    /// `test function` をチャンクにしない。数だけを残す。
    Excluded,
    /// `test function` もほかの関数と同じくチャンクにする。
    Included,
}

impl FileChunks {
    /// そのファイルにある関数・メソッドを、構文木からすべて切り出す。
    ///
    /// `tree` はそのファイルの構文木、`path` は切り出したチャンクに持たせる位置。
    /// 入れ子になった関数は外側と内側の両方が返る。**別のファイルに同じ形の内側が
    /// あれば見つけたい**ので、外側に含まれることを理由に落とさない。
    ///
    /// 構文エラーのある関数はチャンクにせず、始まりの行だけを残す
    /// ([`Chunk::find_enclosing`] が [`ChunkingError::UnparsableFunction`] で断るのと同じ扱い)。
    ///
    /// `test_functions` は `test function` をチャンクにするか。[`TestFunctions::Excluded`] で
    /// 外した関数は、構文エラーがあっても始まりの行には入れず、**数だけを残す**
    /// （比べるつもりの無い関数を「切り出せなかった」と出さない）。外すのはその関数だけで、
    /// 本体の中に書いた関数は印が付いていないので残る（入れ子の扱いと同じ）。
    /// Swift の extension は、この構文木の中に継承元を確認できる型宣言がある場合に照合する。
    pub fn from_tree(tree: &SyntaxTree<'_>, path: &Path, test_functions: TestFunctions) -> Self {
        let mut swift_test_classes = SwiftTestClasses::default();
        if tree.grammar() == Grammar::Swift && test_functions == TestFunctions::Excluded {
            swift_test_classes.record_declarations_in(tree, path);
        }
        Self::from_tree_with_test_classes(tree, path, test_functions, &swift_test_classes)
    }

    /// 同一ファイルか、同じテストターゲットで見つかった Swift の型宣言を使って切り出す。
    pub(crate) fn from_tree_with_test_classes(
        tree: &SyntaxTree<'_>,
        path: &Path,
        test_functions: TestFunctions,
        swift_test_classes: &SwiftTestClasses,
    ) -> Self {
        let imports = ImportSet::from_tree(tree, path);
        let mut chunks = Vec::new();
        let mut unparsable_starts = Vec::new();
        let mut excluded_test_function_count = 0;

        for node in tree.named_descendants() {
            if !is_chunk_node(node, tree.grammar()) {
                continue;
            }

            let excluded_test_function = test_functions == TestFunctions::Excluded
                && is_test_function(node, tree, path, swift_test_classes);
            if excluded_test_function {
                excluded_test_function_count += 1;
                continue;
            }

            let lines = line_range_of(node);
            if node.has_error() {
                unparsable_starts.push(lines.start());
                continue;
            }

            chunks.push(Chunk::from_node(
                node,
                path,
                tree.source(),
                tree.grammar(),
                imports.clone(),
            ));
        }

        Self {
            chunks,
            unparsable_starts,
            excluded_test_function_count,
        }
    }

    /// 切り出せたチャンク。ソースに書かれた順に並ぶ。
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// 構文エラーで切り出せなかった関数の、始まりの行。
    pub fn unparsable_starts(&self) -> &[LineNumber] {
        &self.unparsable_starts
    }

    /// [`TestFunctions::Excluded`] で外した `test function` の数。`Included` なら 0。
    pub fn excluded_test_function_count(&self) -> usize {
        self.excluded_test_function_count
    }
}

/// チャンクを切り出せなかった理由。
///
/// 「切り出せなかった」を既定値で埋めずに構造へ出す
/// (rules/architecture.md「取れなかったシグナルを既定値で埋めない」)。
/// 3 つに分けているのは、利用者が直す先がそれぞれ違うため。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkingError {
    /// 指定行がソースの行数を超えている。保持しているのはソースの行数。
    LineBeyondSource { total_lines: usize },
    /// 指定行を含む関数が見つからない。
    NoEnclosingFunction,
    /// 指定行を含む関数に構文エラーがある。保持しているのは始まりの行。
    ///
    /// 「閉じるブレースが無い」に限らないのは、構文木から見えるのが
    /// **その関数が構文として壊れていること**までのため。閉じ忘れはその一例。
    UnparsableFunction { start: LineNumber },
}

impl fmt::Display for ChunkingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineBeyondSource { total_lines } => {
                write!(formatter, "ソースは {total_lines} 行しかありません")
            }
            Self::NoEnclosingFunction => {
                write!(formatter, "指定行を含む関数が見つかりません")
            }
            Self::UnparsableFunction { start } => {
                write!(
                    formatter,
                    "{start} 行目から始まる関数に構文エラーがあります"
                )
            }
        }
    }
}

impl Error for ChunkingError {}

/// 代入を表すノードの種別。左辺が関数の名前になる形を見分けるのに使う。
const ASSIGNMENT_KIND: &str = "assignment_expression";

/// 識別子 1 つを表すノードの種別。
const IDENTIFIER_KIND: &str = "identifier";

/// TypeScript / TSX でチャンクとして拾うノードの種別。**他の grammar には当てない。**
///
/// 「関数・メソッド 1 つ分」を tree-sitter の語彙に写したもの
/// (rules/naming.md「このツールの語彙を固定する」の `chunk`)。
/// クラスのメソッドとオブジェクトのメソッドは、grammar が同じ `method_definition` で表す。
///
/// `class_declaration` を入れないのは、比較の単位がメソッドだから。
const CHUNK_KINDS: [&str; 6] = [
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "generator_function",
    "arrow_function",
    "method_definition",
];

/// Rust でチャンクとして拾うノードの種別。
///
/// 自由関数も `impl` / トレイト実装のメソッドも `function_item`。`impl_item` を入れないのは、
/// 比較の単位がメソッドだから。本体のないトレイトの宣言 (`function_signature_item`) は比較しない。
const RUST_CHUNK_KIND: &str = "function_item";

/// Java でチャンクにするノードの種別。
///
/// メソッド・コンストラクタ・record の compact constructor。本体のない interface の抽象メソッドは
/// Rust の `function_signature_item` と同じく比較しない。`lambda_expression` は Rust の
/// クロージャと同じく入れない。
const JAVA_CHUNK_KINDS: [&str; 3] = [
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
];

/// Swift でチャンクとして拾うノードの種別。
///
/// メソッドも自由関数と同じ `function_declaration`。`struct` / `class` / `enum` / `extension` は
/// どれも `class_declaration` で、入れないのは比較の単位がメソッドだから。本体のない
/// protocol の要求（`protocol_function_declaration`）とクロージャ（`lambda_literal`）は、
/// Rust の `function_signature_item` とクロージャと同じ理由で比較しない。
/// `subscript` と computed property の `get` / `set`・`willSet` / `didSet` も入れていない。
/// hover が返すのはメンバーとしての型で、関数とは 1 段ずれる（TypeScript の `accessor` と同じ）ため、
/// 読み方を決めるまではチャンクにしない（中の行は囲む関数が無ければ切り出せない）。
const SWIFT_CHUNK_KINDS: [&str; 3] = [SWIFT_FUNCTION_KIND, "init_declaration", SWIFT_DEINIT_KIND];

/// Swift の関数・メソッドのノードの種別。TypeScript の関数宣言と同じ綴りなので、
/// 種別だけでは grammar を見分けられない。
const SWIFT_FUNCTION_KIND: &str = "function_declaration";

/// Swift の `deinit` のノードの種別。
const SWIFT_DEINIT_KIND: &str = "deinit_declaration";

/// Swift の引数 1 つ分のノードの種別。引数リストの包みは無く、宣言の直接の子として並ぶ。
const SWIFT_PARAMETER_KIND: &str = "parameter";

/// そのノードが、grammar ごとのチャンク種別に当たるか。
fn is_chunk_node(node: Node<'_>, grammar: Grammar) -> bool {
    match grammar {
        Grammar::TypeScript | Grammar::Tsx => CHUNK_KINDS.contains(&node.kind()),
        Grammar::Rust => {
            node.kind() == RUST_CHUNK_KIND && node.child_by_field_name("body").is_some()
        }
        Grammar::Java => {
            JAVA_CHUNK_KINDS.contains(&node.kind()) && node.child_by_field_name("body").is_some()
        }
        Grammar::Swift => {
            SWIFT_CHUNK_KINDS.contains(&node.kind()) && node.child_by_field_name("body").is_some()
        }
    }
}

/// 属性を表すノードの種別。Rust の文法では、付けた相手の**直前の兄弟**として並ぶ。
const ATTRIBUTE_ITEM_KIND: &str = "attribute_item";

/// 属性と付けた相手の間に挟まってよいノードの種別（`///` の doc も行コメント）。
const COMMENT_KINDS: [&str; 2] = ["line_comment", "block_comment"];

/// テストの印とみなす属性のパスの、末尾の区切り。
///
/// `#[test]` / `#[tokio::test]` / `#[async_std::test]` がこれに当たる。**一覧から漏れた属性
/// （`#[rstest]` など）の関数はチャンクとして残る**ので、漏れても外す前と同じ振る舞いに
/// 倒れるだけ（`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」）。
/// 逆に末尾だけを見るので、テストでない `#[foo::test]` の関数も外す。外した数は
/// 走査の出力に出るので、黙って消えはしない。
const TEST_ATTRIBUTE_NAME: &str = "test";

/// そのノードが言語ごとの印を持つ `test function` か。
///
/// Rust の `#[cfg(test)]` や TypeScript のファイル名は見ない。**印の付かないヘルパーは、別の
/// テストモジュールの同じヘルパーと比べたい**（`rules/testing.md`「テスト用ヘルパーの置き場所」）。
fn is_test_function(
    node: Node<'_>,
    tree: &SyntaxTree<'_>,
    path: &Path,
    swift_test_classes: &SwiftTestClasses,
) -> bool {
    let source = tree.source();
    match tree.grammar() {
        Grammar::Rust => has_test_attribute(node, source),
        Grammar::TypeScript | Grammar::Tsx => is_typescript_test_callback(node, source),
        Grammar::Java => has_java_test_annotation(node, source),
        Grammar::Swift => is_swift_test_function(node, source, path, swift_test_classes),
    }
}

/// Java の宣言の修飾子を載せるノードの種別。フィールドではなく名前の無い子として並ぶ。
const JAVA_MODIFIERS_KIND: &str = "modifiers";

/// Java の注釈のノードの種別。引数なし（`@Test`）と引数付き（`@Test(timeout = 1)`）。
const JAVA_ANNOTATION_KINDS: [&str; 2] = ["marker_annotation", "annotation"];

/// テストの印とみなす Java の注釈の名前が、**後ろで一致する**綴り。
///
/// 修飾付き（`org.junit.Test`）も綴り全体の後ろで見る。最後の区切り以降で比べても答えは同じ。
///
/// `@Test` / `@ParameterizedTest` / `@RepeatedTest` / `@org.junit.Test` がこれに当たり、
/// `@TestFactory` / `@TestTemplate` は当たらない。Rust の [`TEST_ATTRIBUTE_NAME`] と同じく
/// **一覧から漏れた注釈のメソッドはチャンクとして残る**
/// （`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」）。
/// 逆に後ろだけを見るので、テストでない `@BeforeTest` / `@AfterTest`（TestNG の準備）の
/// メソッドも外す。外した数は走査の出力に出るので、黙って消えはしない。
const JAVA_TEST_ANNOTATION_SUFFIX: &str = "Test";

/// Java の宣言の修飾子に、名前が [`JAVA_TEST_ANNOTATION_SUFFIX`] で終わる注釈があるか。
///
/// Rust の属性と違い、注釈は宣言自身の子（`modifiers`）に入る。**直下の `modifiers` だけを見る** —
/// 子孫まで降りると、引数の注釈（`@Test int x`）や本体の中の匿名クラスのメソッドの注釈を拾う。
/// 型パラメータの後ろの注釈（`<T> @Test void m()`）は `modifiers` の外に並ぶので見ず、
/// そのメソッドはチャンクとして残る。
fn has_java_test_annotation(node: Node<'_>, source: &str) -> bool {
    let mut cursor = node.walk();
    let Some(modifiers) = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == JAVA_MODIFIERS_KIND)
    else {
        return false;
    };

    let mut cursor = modifiers.walk();
    modifiers
        .named_children(&mut cursor)
        .filter(|modifier| JAVA_ANNOTATION_KINDS.contains(&modifier.kind()))
        .filter_map(|annotation| annotation.child_by_field_name(NAME_FIELD))
        .filter_map(|name| source.get(name.byte_range()))
        .any(|name| name.ends_with(JAVA_TEST_ANNOTATION_SUFFIX))
}

/// Rust の関数にテストの印の属性が付いているか。
pub(super) fn has_test_attribute(node: Node<'_>, source: &str) -> bool {
    has_attribute(node, source, is_test_attribute)
}

/// コメントを挟んで直前に並ぶ Rust 外部属性のどれかが条件を満たすか。
pub(super) fn has_attribute(
    node: Node<'_>,
    source: &str,
    matches_attribute: fn(Node<'_>, &str) -> bool,
) -> bool {
    let mut sibling = node.prev_named_sibling();
    while let Some(previous) = sibling {
        if previous.kind() == ATTRIBUTE_ITEM_KIND && matches_attribute(previous, source) {
            return true;
        }

        let still_attached =
            previous.kind() == ATTRIBUTE_ITEM_KIND || COMMENT_KINDS.contains(&previous.kind());
        if !still_attached {
            return false;
        }
        sibling = previous.prev_named_sibling();
    }
    false
}

/// Swift Testing のテストの印とみなす属性の名前。`@Test` / `@Testing.Test` がこれに当たる。
const SWIFT_TEST_ATTRIBUTE_NAME: &str = "Test";

/// XCTest がテストとして走らせるメソッドの名前の接頭辞。
const XCTEST_METHOD_PREFIX: &str = "test";

/// XCTest のテストを持つクラスが継承する型の名前。
const XCTEST_CASE_NAME: &str = "XCTestCase";

/// 単一ファイルか、所属を確かめた一つのテストターゲット内の最上位の Swift 型宣言。
/// 同名宣言が複数ある場合は extension のメソッドを残す。
#[derive(Default)]
pub(crate) struct SwiftTestClasses(BTreeMap<String, SwiftTypeDeclaration>);

enum SwiftTypeDeclaration {
    DirectXCTestCase { visible_only_in: Option<PathBuf> },
    OtherOrAmbiguous,
}

impl SwiftTestClasses {
    pub(crate) fn record_declarations_in(&mut self, tree: &SyntaxTree<'_>, path: &Path) {
        let root = tree.root_node();
        let mut cursor = root.walk();
        for declaration in root.named_children(&mut cursor) {
            let declaration_type = match declaration.kind() {
                "class_declaration" => match swift_declaration_kind_of(declaration) {
                    Some("class") if directly_inherits_xctest_case(declaration, tree.source()) => {
                        SwiftTypeDeclaration::DirectXCTestCase {
                            visible_only_in: has_swift_file_visibility(declaration)
                                .then(|| path.to_path_buf()),
                        }
                    }
                    Some("class" | "struct" | "enum" | "actor") => {
                        SwiftTypeDeclaration::OtherOrAmbiguous
                    }
                    _ => continue,
                },
                "protocol_declaration" | "typealias_declaration" => {
                    SwiftTypeDeclaration::OtherOrAmbiguous
                }
                _ => continue,
            };
            let Some(name) = declaration
                .child_by_field_name(NAME_FIELD)
                .and_then(|name| swift_simple_type_name_of(name, tree.source()))
            else {
                continue;
            };
            self.insert(name.to_owned(), declaration_type);
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        for (name, declaration) in other.0 {
            self.insert(name, declaration);
        }
    }

    fn insert(&mut self, name: String, declaration: SwiftTypeDeclaration) {
        self.0
            .entry(name)
            .and_modify(|known| *known = SwiftTypeDeclaration::OtherOrAmbiguous)
            .or_insert(declaration);
    }

    fn directly_inherits_xctest_case(&self, name: &str, path: &Path) -> bool {
        match self.0.get(name) {
            Some(SwiftTypeDeclaration::DirectXCTestCase { visible_only_in }) => visible_only_in
                .as_deref()
                .is_none_or(|declared| declared == path),
            _ => false,
        }
    }
}

/// ファイル間で拡張先を照合するまで、チャンク化を待つ必要のある XCTest 形のメソッドがあるか。
pub(crate) fn has_xctest_extension_candidates(tree: &SyntaxTree<'_>) -> bool {
    let source = tree.source();
    let root = tree.root_node();
    let mut cursor = root.walk();
    root.named_children(&mut cursor)
        .filter(|node| swift_declaration_kind_of(*node) == Some("extension"))
        .filter(|node| {
            node.child_by_field_name(NAME_FIELD)
                .and_then(|name| swift_simple_type_name_of(name, source))
                .is_some()
        })
        .filter_map(|node| node.child_by_field_name("body"))
        .any(|body| {
            let mut cursor = body.walk();
            body.named_children(&mut cursor).any(|method| {
                is_chunk_node(method, Grammar::Swift)
                    && has_xctest_method_shape(method, source)
                    && !has_swift_test_attribute(method, source)
            })
        })
}

/// トップレベルの `private` / `fileprivate` 型は別ファイルの拡張先にできない。
fn has_swift_file_visibility(declaration: Node<'_>) -> bool {
    let Some(modifiers) = swift_modifiers_of(declaration) else {
        return false;
    };
    let mut cursor = modifiers.walk();
    modifiers.named_children(&mut cursor).any(|modifier| {
        modifier.kind() == "visibility_modifier"
            && modifier
                .child(0)
                .is_some_and(|keyword| matches!(keyword.kind(), "private" | "fileprivate"))
    })
}

/// Swift の関数が `test function` か。`@Test` の属性（Swift Testing）か、
/// `XCTestCase` を直接継承したクラスか、その extension に直接書いた引数なしの `func test…`。
///
/// **XCTest は継承と引数まで確かめる。** 名前の接頭辞だけで外すと、`test` で始まる普通の関数や、
/// XCTest が走らせない引数付きのヘルパーまで外す。間接継承や、拡張先の宣言が見つからない
/// メソッドはチャンクとして残る。`static` / `private` は見ないので、XCTest が走らせない
/// `static func test…` なども外れる（比べない側へ倒れる。外した数は走査の出力に出る）。
fn is_swift_test_function(
    node: Node<'_>,
    source: &str,
    path: &Path,
    swift_test_classes: &SwiftTestClasses,
) -> bool {
    if has_swift_test_attribute(node, source) {
        return true;
    }
    has_xctest_method_shape(node, source)
        && is_in_xctest_case(node, source, path, swift_test_classes)
}

fn has_xctest_method_shape(node: Node<'_>, source: &str) -> bool {
    if node.kind() != SWIFT_FUNCTION_KIND {
        return false;
    }
    let named_like_a_test = node
        .child_by_field_name(NAME_FIELD)
        .and_then(|name| source.get(name.byte_range()))
        .is_some_and(|name| name.starts_with(XCTEST_METHOD_PREFIX));
    if !named_like_a_test {
        return false;
    }
    let mut cursor = node.walk();
    !node
        .named_children(&mut cursor)
        .any(|child| child.kind() == SWIFT_PARAMETER_KIND)
}

/// Swift の宣言の属性に `@Test` があるか。
///
/// 属性は `modifiers` の子として見る。grammar の `node-types.json` は宣言の直接の子にも
/// `attribute` を許すが、前置きの修飾子・改行・引数付きの `@Test` を並べても `modifiers` の下に
/// しか並ばなかった。見落とした形は印の無い関数としてチャンクに残る（比べる側へ倒れる）。
fn has_swift_test_attribute(node: Node<'_>, source: &str) -> bool {
    let Some(modifiers) = swift_modifiers_of(node) else {
        return false;
    };
    let mut modifier_cursor = modifiers.walk();
    let mut attributes = modifiers
        .named_children(&mut modifier_cursor)
        .filter(|modifier| modifier.kind() == "attribute");
    attributes.any(|attribute| {
        let mut attribute_cursor = attribute.walk();
        attribute
            .named_children(&mut attribute_cursor)
            .find(|child| child.kind() == "user_type")
            .is_some_and(|name| {
                swift_type_name_tail_of(name, source) == Some(SWIFT_TEST_ATTRIBUTE_NAME)
            })
    })
}

fn swift_modifiers_of(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == "modifiers")
}

/// その関数は XCTestCase のサブクラスか、既知のサブクラスの extension の直接のメンバーか。
fn is_in_xctest_case(
    node: Node<'_>,
    source: &str,
    path: &Path,
    swift_test_classes: &SwiftTestClasses,
) -> bool {
    let Some(declaration) = node
        .parent()
        .filter(|body| body.kind() == "class_body")
        .and_then(|body| body.parent())
        .filter(|declaration| declaration.kind() == "class_declaration")
    else {
        return false;
    };
    match swift_declaration_kind_of(declaration) {
        Some("class") => directly_inherits_xctest_case(declaration, source),
        Some("extension") => declaration
            .child_by_field_name(NAME_FIELD)
            .and_then(|name| swift_simple_type_name_of(name, source))
            .is_some_and(|name| swift_test_classes.directly_inherits_xctest_case(name, path)),
        _ => false,
    }
}

fn swift_declaration_kind_of(declaration: Node<'_>) -> Option<&'static str> {
    Some(declaration.child_by_field_name("declaration_kind")?.kind())
}

fn directly_inherits_xctest_case(declaration: Node<'_>, source: &str) -> bool {
    let mut cursor = declaration.walk();
    declaration
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "inheritance_specifier")
        .filter_map(|specifier| specifier.child_by_field_name("inherits_from"))
        .any(|parent| swift_type_name_tail_of(parent, source) == Some(XCTEST_CASE_NAME))
}

/// 非修飾の型名。`Module.Tests` や `Box<Int>` の末尾だけを使うと別の宣言を拾うので残す。
fn swift_simple_type_name_of<'source>(
    node: Node<'_>,
    source: &'source str,
) -> Option<&'source str> {
    let name = match node.kind() {
        "type_identifier" => node,
        "user_type" => {
            let mut cursor = node.walk();
            let mut parts = node
                .named_children(&mut cursor)
                .filter(|part| !part.is_extra());
            let name = parts.next()?;
            if name.kind() != "type_identifier" || parts.next().is_some() {
                return None;
            }
            name
        }
        _ => return None,
    };
    if name.is_missing() || name.has_error() {
        return None;
    }
    let name = source.get(name.byte_range())?;
    Some(
        name.strip_prefix('`')
            .and_then(|name| name.strip_suffix('`'))
            .unwrap_or(name),
    )
}

/// `user_type` の末尾の型名の綴り。`XCTest.XCTestCase` なら `XCTestCase`。
///
/// 末尾で見るのは、モジュールで修飾した綴り（`@Testing.Test`）も同じ印として拾うため
/// （Rust の `#[tokio::test]` を末尾で見るのと同じ形）。
fn swift_type_name_tail_of<'source>(
    user_type: Node<'_>,
    source: &'source str,
) -> Option<&'source str> {
    if user_type.kind() != "user_type" {
        return None;
    }
    let mut cursor = user_type.walk();
    let last = user_type
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "type_identifier")
        .last()?;
    source.get(last.byte_range())
}

/// `describe` / `it` / `test`（`.only` / `.skip` を含む）の第2引数の関数か。
///
/// 呼び出し名だけのヒューリスティックで、同名の業務 API も対象になる。
/// 別名・namespace・未知の修飾は残す。ファイル丸ごとの除外はヘルパーまで失うので行わない。
fn is_typescript_test_callback(node: Node<'_>, source: &str) -> bool {
    if !matches!(node.kind(), "arrow_function" | "function_expression") {
        return false;
    }
    let argument = transparent_wrappers_of(node)
        .last()
        .copied()
        .unwrap_or(node);
    let Some(arguments) = argument
        .parent()
        .filter(|parent| parent.kind() == "arguments")
    else {
        return false;
    };
    let mut cursor = arguments.walk();
    let mut values = arguments
        .named_children(&mut cursor)
        .filter(|child| child.kind() != "comment");
    let Some(first) = values.next() else {
        return false;
    };
    // spread の後ろは実際の第2引数と確定できないので、通常のチャンクとして残す。
    let is_second_argument = first.kind() != "spread_element" && values.next() == Some(argument);
    if !is_second_argument {
        return false;
    }
    let Some(call) = arguments
        .parent()
        .filter(|parent| parent.kind() == "call_expression")
    else {
        return false;
    };
    call.child_by_field_name("function")
        .is_some_and(|callee| is_typescript_test_callee(callee, source))
}

/// 既知のテスト登録関数の綴りか。修飾は `.only` / `.skip` の1段だけを認める。
fn is_typescript_test_callee(callee: Node<'_>, source: &str) -> bool {
    if callee.kind() == IDENTIFIER_KIND {
        return matches!(
            source.get(callee.byte_range()),
            Some("describe" | "it" | "test")
        );
    }
    if callee.kind() != "member_expression" {
        return false;
    }
    let Some(object) = callee.child_by_field_name("object") else {
        return false;
    };
    let Some(property) = callee.child_by_field_name("property") else {
        return false;
    };
    let known_modifier = matches!(source.get(property.byte_range()), Some("only" | "skip"));
    object.kind() == IDENTIFIER_KIND && known_modifier && is_typescript_test_callee(object, source)
}

/// その属性（`attribute_item`）のパスの末尾が [`TEST_ATTRIBUTE_NAME`] か。
///
/// 引数付きの属性（`#[cfg(test)]`）はパスが `cfg` なので当たらない。
fn is_test_attribute(attribute_item: Node<'_>, source: &str) -> bool {
    let Some(path) = attribute_item
        .named_child(0)
        .and_then(|attribute| attribute.named_child(0))
    else {
        return false;
    };
    let Some(path_text) = source.get(path.byte_range()) else {
        return false;
    };
    path_text.rsplit("::").next() == Some(TEST_ATTRIBUTE_NAME)
}

/// オーバーロード宣言を表すノードの種別。
///
/// TypeScript はオーバーロードを、本体を持つ実装 1 つと、その手前に並ぶ**本体の無い
/// 同名の宣言**で書く。宣言は [`CHUNK_KINDS`] に無いのでチャンクにならず、
/// 実装のチャンクの側から辿ることになる。
///
/// **一覧から漏れた種別は「見つからなかった」に倒れる。** 数が合わなければ
/// `semantics` が集合を組み立てないので、漏れは偽陰性になる
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
const OVERLOAD_DECLARATION_KINDS: [&str; 2] = ["function_signature", "method_signature"];

/// 名前を載せるフィールド。
const NAME_FIELD: &str = "name";

/// クラスの静的なメンバーを表す修飾子の種別。
const STATIC_MODIFIER: &str = "static";

/// プロパティへ書く側のアクセサを表す修飾子の種別。
const SETTER_MODIFIER: &str = "set";

/// 戻り値の型注釈を載せるフィールド。
const RETURN_TYPE_FIELD: &str = "return_type";

/// 引数リストを載せるフィールド。
const PARAMETERS_FIELD: &str = "parameters";

/// 括弧を省いた 1 引数のアロー（`x => x`）が、その 1 つを載せるフィールド。
///
/// **引数リストのノードにならない**ので、[`PARAMETERS_FIELD`] では拾えない。
const PARAMETER_FIELD: &str = "parameter";

/// 型注釈を載せるフィールド。
const TYPE_FIELD: &str = "type";

/// 引数リストが並べる、引数 1 つ分のノードの種別。
///
/// **コメントも引数リストの名前付きの子になる**（`set value(/* why */ next: T)`）ので、
/// 名前付きの子をそのまま数えると**注釈を書いてある setter が「省かれている」側へ落ちる**。
///
/// **許可リストにする。** 一覧から漏れた種別は本数が合わなくなり、
/// 「省かれている」へ倒れる（偽陰性）
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
const PARAMETER_KINDS: [&str; 2] = ["required_parameter", "optional_parameter"];

/// **書かれた型をその式の型として言い切る**包みの種別。
///
/// `x as T` と `<T>x` の 2 つで、どちらも hover が返す綴りは書かれた `T` になる。
///
/// **許可リストにする。** 値を通すだけの包み（`syntax::tree` の
/// `TRANSPARENT_EXPRESSION_KINDS`）には**型を言い切らないもの**が混じっており、
/// `satisfies` は書かれた型と照らし合わせるだけで**推論された型をそのまま残す**
/// （`tsc 5.9.3` で実測: `((x: R) => makeA()) satisfies (x: R) => unknown` の型は
/// `(x: R) => string`）。一覧から漏れた種別は「省かれている」へ倒れる（偽陰性）
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
const TYPE_ASSERTION_KINDS: [&str; 2] = ["as_expression", "type_assertion"];

/// 指定行を含むチャンクノードのうち、もっとも内側のもの。1 つも無ければ `None`。
///
/// 内側かどうかはバイト範囲の短さで決める。入れ子になったノードは必ず外側の範囲に
/// 収まるので、短いほうが内側になる。
fn innermost_chunk_node<'tree>(
    tree: &'tree SyntaxTree<'_>,
    line: LineNumber,
) -> Option<Node<'tree>> {
    tree.named_descendants()
        .into_iter()
        .filter(|node| is_chunk_node(*node, tree.grammar()))
        .filter(|node| line_range_of(*node).contains(line))
        .min_by_key(|node| node.byte_range().len())
}

/// そのチャンクの名前が置かれている位置。名前が無ければ `None`。
///
/// `source` はそのノードを含むファイル全体のソース。
fn name_position_of(node: Node<'_>, source: &str) -> Option<SourcePosition> {
    source_position_of(name_node_of(node)?, source)
}

/// grammar ごとに、そのチャンクの hover を向ける先のノード（多くは名前）。無ければ `None`。
fn chunk_name_node_of(node: Node<'_>, grammar: Grammar) -> Option<Node<'_>> {
    match grammar {
        Grammar::TypeScript | Grammar::Tsx | Grammar::Rust | Grammar::Java => name_node_of(node),
        Grammar::Swift => swift_name_node_of(node),
    }
}

/// Swift のチャンクの、hover を向ける先のノード。
///
/// `init` / `deinit` は名前のノードを持たないので、**その字句**を指す。`None`（無名として
/// 尋ねない）にすると Stage 2 で測れない側へ倒れる。`init` の字句は grammar が `name`
/// フィールドに載せる。
///
/// **[`name_node_of`] を通さない。** あちらは名前が無いと親（代入先）へ登る TypeScript の
/// 形で、`deinit` では囲む型の本体から名前を探しにいく。
fn swift_name_node_of(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == SWIFT_DEINIT_KIND {
        let mut cursor = node.walk();
        return node
            .children(&mut cursor)
            .find(|child| child.kind() == "deinit");
    }
    node.child_by_field_name(NAME_FIELD)
}

/// Swift のチャンクのシグネチャに書かれた型名と、メンバーを直接囲む型の綴りに書かれた型名。
///
/// **囲む型も尋ねる。** hover の綴りには出ないが、`syntax::swift_callable` がレシーバ・
/// `init` の値の型・レシーバの制約として綴りに足すので、比較に残る型名になる
/// （型引数と `where` の右辺を含む）。
fn swift_type_references_of(node: Node<'_>, source: &str) -> Vec<TypeReference> {
    let mut references = swift_callable::type_references_of(node, source);
    for enclosing in swift_callable::enclosing_type_references_of(node, source) {
        if !references
            .iter()
            .any(|reference| reference.name() == enclosing.name())
        {
            references.push(enclosing);
        }
    }
    references
}

/// Swift のチャンクが、注釈を省ける位置それぞれに注釈を書いたか。
///
/// 引数の型は省けないので、引数はどれも「書かれている」。省けるのは関数の戻り値だけ
/// （省くと `Void`）。省いた戻り値は推論ではなく `Void` に決まるが、書いたかどうかを構文のまま
/// 運ぶ。型シグネチャの側は省いた戻り値を `()` と読み、この答えを使わない（`syntax::swift_callable`）。`init` / `deinit` は戻り値を**注釈できない**位置で、`init` は囲む型の
/// 宣言が値の型を書いているので「書かれている」に数える（TypeScript のコンストラクタと同じ）。
fn swift_annotated_positions_of(node: Node<'_>) -> AnnotatedPositions {
    let omits_return_type =
        node.kind() == SWIFT_FUNCTION_KIND && node.child_by_field_name(RETURN_TYPE_FIELD).is_none();
    let value_type = if omits_return_type {
        TypeAnnotation::Omitted
    } else {
        TypeAnnotation::Written
    };
    let mut cursor = node.walk();
    let parameters = node
        .named_children(&mut cursor)
        .filter(|child| child.kind() == SWIFT_PARAMETER_KIND)
        .map(|_| TypeAnnotation::Written)
        .collect();

    AnnotatedPositions::Declared {
        value_type,
        parameters,
    }
}

/// そのチャンクの名前になっている識別子のノード。無名なら `None`。
///
/// 自分の `name` を持たないチャンク（無名の関数式・アロー関数）は、**代入先の名前**を
/// 使う。`const format = (…) => …` の `format`、クラスのプロパティ、オブジェクトの
/// プロパティがこれで、grammar 上はそれぞれ親ノードの `name` / `key` に載っている。
///
/// **Why（自分の名前を先に見る）**: `const named = function inner(…) {}` は両方持つ。
/// 代入先を指すと**変数に書かれた型**が返るので、注釈が付いていれば
/// （`const named: Formatter = function inner(…)`）関数自身の型ではなくその注釈を見ることになる。
///
/// 名前を探すのは値を通すだけの包みを抜けた先（[`unwrapped_parent_of`]）。
/// `const wrapped = ((…) => …) as Formatter` は、包みの位置で止めると
/// **サーバは答えられるのに尋ねに行けない**。
fn name_node_of(node: Node<'_>) -> Option<Node<'_>> {
    if let Some(name) = node.child_by_field_name(NAME_FIELD) {
        return Some(name);
    }

    let parent = unwrapped_parent_of(node)?;
    if let Some(name) = parent
        .child_by_field_name(NAME_FIELD)
        .or_else(|| parent.child_by_field_name("key"))
    {
        return Some(name);
    }

    assigned_name_of(parent)
}

/// そのチャンクの [`OverloadDeclaration`]（hover を向ける先と、**その宣言の**
/// 値の型の注釈の有無）。ソースに書かれた順。
///
/// `node` はチャンクのノード、`source` はそれを含むファイル全体のソース。
/// オーバーロードされていなければ空。
///
/// **構文木のノードを返す [`overload_declaration_nodes_of`] と返すものが違う。**
/// あちらは型名を集める側（[`signature_nodes_of`]）が使う。
///
/// **名前の位置を作れない宣言は落ちる。** hover を向ける先が無いので集合を揃えられず、
/// 本数が合わなくなった時点で `semantics` が「測れない」と答える
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
fn overload_declarations_of(node: Node<'_>, source: &str) -> Vec<OverloadDeclaration> {
    overload_declaration_nodes_of(node, source)
        .into_iter()
        .filter_map(|declaration| {
            Some(OverloadDeclaration {
                name_position: name_position_of(declaration, source)?,
                annotated: annotated_positions_of(declaration, source),
            })
        })
        .collect()
}

/// そのノードの宣言が、注釈を省ける位置それぞれに注釈を書いたか。
///
/// `node` はチャンクのノード（またはそのオーバーロード宣言）、`source` は
/// それを含むファイル全体のソース。
///
/// **「書かれている」へ倒すのは、その位置の綴りがソースのどこかに書かれていると
/// 言い切れるときだけ。** 言い切れない形はすべて「省かれている」に落ちるので、
/// 漏れは偽陰性（測れる答えを 1 つ落とす）に倒れる
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
fn annotated_positions_of(node: Node<'_>, source: &str) -> AnnotatedPositions {
    // 外側の型が綴り全体を決める形（`const handler: Handler = (x) => x`）。
    // hover はその型を返すので、どの位置にも推論された型名は現れない
    if outer_type_decides_the_spelling(node) {
        return AnnotatedPositions::AllWritten;
    }

    AnnotatedPositions::Declared {
        value_type: value_type_annotation_of(node, source),
        parameters: parameter_annotations_of(node),
    }
}

/// そのノードの引数ごとの注釈の有無。**ソースに書かれた順。**
///
/// `node` はチャンクのノード（またはそのオーバーロード宣言）。
///
/// **既定値つきの引数は注釈を省ける**ので、値の型と同じくソースに書かれていない綴りが
/// hover に現れる（`function echo(received = buildLocal())` は `received?: Receipt`）。
///
/// **括弧を省いた 1 引数のアロー（`x => x`）は引数リストのノードを持たない。**
/// その形には注釈を書けないので、1 つ分の「省かれている」にする。
/// 数を 0 と答えると、綴りの側と揃わず `semantics` が引数の位置すべてを
/// 省かれた扱いへ倒すことになる（同じ答えだが、理由が「揃わなかった」に変わる）。
fn parameter_annotations_of(node: Node<'_>) -> Vec<TypeAnnotation> {
    let Some(parameters) = node.child_by_field_name(PARAMETERS_FIELD) else {
        if node.child_by_field_name(PARAMETER_FIELD).is_some() {
            return vec![TypeAnnotation::Omitted];
        }
        return Vec::new();
    };

    let mut cursor = parameters.walk();
    parameters
        .named_children(&mut cursor)
        .filter(|child| PARAMETER_KINDS.contains(&child.kind()))
        .map(|declared| match declared.child_by_field_name(TYPE_FIELD) {
            Some(_) => TypeAnnotation::Written,
            None => TypeAnnotation::Omitted,
        })
        .collect()
}

/// そのノードの宣言が、値の型に注釈を書いたか。
///
/// `node` はチャンクのノード（またはそのオーバーロード宣言）、`source` は
/// それを含むファイル全体のソース。
///
/// **外側の型が綴り全体を決める形はここへ来ない**（[`annotated_positions_of`] が
/// 先に答える）。
fn value_type_annotation_of(node: Node<'_>, source: &str) -> TypeAnnotation {
    // setter は戻り値を注釈できない。hover が綴るのは受け取る引数の型なので、
    // そちらの注釈を見る（`rules/naming.md`「読める型と書ける型を混ぜない」）
    if is_setter(node) {
        return sole_parameter_annotation_of(node);
    }

    // コンストラクタも戻り値を注釈できないが、hover が綴るのは囲むクラスの名前で、
    // それは**クラスの宣言に書かれている**（`constructed_class_references_of`）
    if constructed_class_of(node, source).is_some() {
        return TypeAnnotation::Written;
    }

    if node.child_by_field_name(RETURN_TYPE_FIELD).is_some() {
        return TypeAnnotation::Written;
    }

    TypeAnnotation::Omitted
}

/// そのチャンクの外側に書かれた型が、hover の綴り全体を決めるか。
///
/// **自分の名前を持つチャンクでは決めない。** hover はその名前を指すので、返るのは
/// 関数自身の型になる（[`name_node_of`] の Why と同じ分かれ目）。
///
/// 決めるのは 2 つ。**型を言い切る包み**（[`TYPE_ASSERTION_KINDS`]）と、
/// **代入先の型注釈**（`const handler: Handler = …`）。
///
/// **言い切る包みは 1 つでもあれば決まる。** `((x) => x) as A satisfies B` の型は `A` で、
/// 外側に `satisfies` が重なっても言い切った型のほうが残る。
///
/// **見るのはこのチャンク自身が持つ注釈だけ。** 宣言と代入が離れている形
/// （`let handler: Handler;` のあとで `handler = (x) => x`）では、hover が返すのは
/// 宣言側の注釈だが、それを辿るには**どの束縛を指しているか**を決める必要がある。
/// 変数の隠蔽・型名の隠蔽・引数の束縛をそれぞれ見分けることになり、
/// **スコープ解決をここで作り直す**ことになる。倒れる向きは偽陰性（測れる答えを失う）。
///
/// **Why not（代入先を宣言まで辿る）**: 一度入れて外した。実コーパス
/// （rxjs 7.8.1 の `src`、尋ねた 517 チャンク）で測ると**取り戻せた `Normalized` は 0 件**で、
/// 代わりに隠蔽を見分け損ねた形が偽陽性へ倒れた。指す先を決めるのは `semantics` の担当で、
/// `syntax` が持つのは**どこを指して尋ねればよいか**まで（`rules/architecture.md`）。
fn outer_type_decides_the_spelling(node: Node<'_>) -> bool {
    if node.child_by_field_name(NAME_FIELD).is_some() {
        return false;
    }

    let asserted = transparent_wrappers_of(node)
        .iter()
        .any(|wrapper| TYPE_ASSERTION_KINDS.contains(&wrapper.kind()));
    let assigned =
        unwrapped_parent_of(node).and_then(|parent| parent.child_by_field_name(TYPE_FIELD));

    asserted || assigned.is_some()
}

/// そのノードが、プロパティへ書く側のアクセサか。
///
/// **読み書きの向きは修飾子のトークンにしか現れず、フィールドには載らない**
/// （静的かどうかを見る [`is_static_member`] と同じ形）。
fn is_setter(node: Node<'_>) -> bool {
    let mut cursor = node.walk();

    node.children(&mut cursor)
        .any(|child| child.kind() == SETTER_MODIFIER)
}

/// 引数を 1 つだけ取るノードの、その引数の注釈の有無。
///
/// 引数がちょうど 1 つでなければ「省かれている」。setter の引数は 1 つと決まっているので、
/// そうなっていない綴りは**読み違えている**ほうへ倒す
/// (`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」)。
fn sole_parameter_annotation_of(node: Node<'_>) -> TypeAnnotation {
    let declared = parameter_annotations_of(node);
    let [sole] = declared.as_slice() else {
        return TypeAnnotation::Omitted;
    };

    *sole
}

/// そのチャンクのシグネチャで、宣言を辿る相手になる型名。
///
/// **コンストラクタは囲むクラス側の型名も足す。** hover は戻り値の型とクラスの型変数の制約を
/// 綴りに載せるのに、メソッドのノードの中には書かれていない（[`constructed_class_references_of`]）。
///
/// **同じ綴りが既にあれば足さない。** 尋ねる先は綴りごとに 1 箇所あればよい
/// （`type_references_of` が同じ理由で 1 つにまとめている）。
fn chunk_type_references_of(node: Node<'_>, source: &str) -> Vec<TypeReference> {
    let mut references = type_references_of(&signature_nodes_of(node, source), source);

    for constructed in constructed_class_references_of(node, source) {
        if references
            .iter()
            .any(|kept| kept.name() == constructed.name())
        {
            continue;
        }
        references.push(constructed);
    }

    references
}

/// そのチャンクの型が書かれているノード。実装のノードと、そのオーバーロード宣言。
///
/// **hover が答える綴りに現れる型名を集める相手**（`type_references_of`）。
/// 集合として比べる以上、宣言にだけ現れる型名も解決の対象になる。
fn signature_nodes_of<'tree>(node: Node<'tree>, source: &str) -> Vec<Node<'tree>> {
    let mut nodes = vec![node];
    nodes.extend(overload_declaration_nodes_of(node, source));

    nodes
}

/// そのチャンクのオーバーロード宣言の**構文木のノード**。ソースに書かれた順。
///
/// 集めるのは**同じスコープにある、同じ名前で同じ側（静的 / インスタンス）の宣言**。
/// TypeScript は同じスコープの同じ側に同名の実装を 2 つ置けないので、そこまで揃えば
/// 同名の宣言はすべてこの実装のものになる。
///
/// **側まで見るのは、クラスが同じ名前の静的メンバーとインスタンスメンバーを持てるため。**
/// 名前だけで結び付けると**本数も 1 対 1 で揃いうる**ので `semantics` の突き合わせでは
/// 落ちず、インスタンスメソッドの集合が静的な側の型で組み上がる。
///
/// **Why not（実装の直前に並ぶ分だけを採る）**: 宣言と実装の間にはコメントが入りうる。
/// 隣接で切ると、コメントの有無で集合が変わる。
fn overload_declaration_nodes_of<'tree>(node: Node<'tree>, source: &str) -> Vec<Node<'tree>> {
    let Some(name) = declared_name_of(node, source) else {
        return Vec::new();
    };
    let Some(scope) = enclosing_scope_of(node) else {
        return Vec::new();
    };
    let is_static = is_static_member(node);

    scope
        .named_children(&mut scope.walk())
        .filter_map(overload_declaration_in)
        .filter(|declaration| {
            let same_name = declared_name_of(*declaration, source) == Some(name);
            let same_side = is_static_member(*declaration) == is_static;

            same_name && same_side
        })
        .collect()
}

/// そのノードが、クラスの静的なメンバーか。
///
/// **静的かどうかは修飾子のトークンにしか現れず、フィールドには載らない。**
/// クラスの外にあるノードはどれも静的ではない。
fn is_static_member(node: Node<'_>) -> bool {
    let mut cursor = node.walk();

    node.children(&mut cursor)
        .any(|child| child.kind() == STATIC_MODIFIER)
}

/// そのノード自身の名前の綴り。自分の `name` を持たなければ `None`。
///
/// **代入先の名前へは降りない**（[`name_node_of`] と違う点）。オーバーロードできるのは
/// 自分の名前で宣言された関数・メソッドだけなので、代入先まで見ると
/// **オーバーロードできない形に同名の宣言を結び付ける**ことになる。
fn declared_name_of<'source>(node: Node<'_>, source: &'source str) -> Option<&'source str> {
    source.get(node.child_by_field_name(NAME_FIELD)?.byte_range())
}

/// その文（またはメンバー）が持つオーバーロード宣言。宣言でなければ `None`。
///
/// `export function f(…);` の宣言は `export_statement` に、`declare` の付いた宣言は
/// さらに別の包みに入る。**包みの種別を数え上げない。** 名前付きの子を 1 つだけ持つ形で
/// 見分けるので、包みが増えても一覧を直さずに済む。
fn overload_declaration_in(statement: Node<'_>) -> Option<Node<'_>> {
    if OVERLOAD_DECLARATION_KINDS.contains(&statement.kind()) {
        return Some(statement);
    }

    let wrapped = statement.named_child(0)?;
    if statement.named_child_count() != 1 || !OVERLOAD_DECLARATION_KINDS.contains(&wrapped.kind()) {
        return None;
    }

    Some(wrapped)
}

/// そのチャンクの兄弟が並ぶノード。
///
/// `export function f(…) {…}` の関数は `export_statement` に包まれるので、
/// 兄弟が並ぶのは 1 つ上になる。**包みの種別を数え上げない**のは
/// [`overload_declaration_in`] と同じ理由で、名前付きの子を 1 つだけ持つ形で見分ける。
fn enclosing_scope_of(node: Node<'_>) -> Option<Node<'_>> {
    let parent = node.parent()?;
    if parent.named_child_count() != 1 {
        return Some(parent);
    }

    parent.parent().or(Some(parent))
}

/// 代入の左辺のうち、問い合わせられる名前になっているノード。代入でなければ `None`。
///
/// `obj.handler = (…) => …` や `exports.run = function (…) {…}` は、宣言ではなく
/// 代入なので親に `name` も `key` も無い。関数の名前になっているのは左辺の側。
///
/// **Why（プロパティを指す）**: 左辺全体（`obj.handler`）の先頭は `obj` で、そこを
/// 指すと入れ物の型が返る。名前として問い合わせられるのはプロパティのほう。
///
/// `target["key"] = …` のように名前になる識別子が無い形は `None`。
fn assigned_name_of(parent: Node<'_>) -> Option<Node<'_>> {
    if parent.kind() != ASSIGNMENT_KIND {
        return None;
    }

    let assigned = parent.child_by_field_name("left")?;
    if let Some(property) = assigned.child_by_field_name("property") {
        return Some(property);
    }
    if assigned.kind() == IDENTIFIER_KIND {
        return Some(assigned);
    }

    None
}

/// そのノードが覆っている行範囲。
fn line_range_of(node: Node<'_>) -> LineRange {
    let start_index = node.start_position().row;
    let end_index = node.end_position().row;

    LineRange::starting_at(
        LineNumber::from_index(start_index),
        end_index.saturating_sub(start_index),
    )
}

/// その行範囲のソース。行の区切りは改行 1 文字。
///
/// ノードが覆っているテキストではなく**行ごと**採る。ノードは行の途中から始まることが
/// あり（`export function f() {}` の `function` は `export ` の後ろ）、そこだけを持つと
/// `lines` が指す範囲と `source` の中身がずれる。
fn source_of_lines(source: &str, lines: LineRange) -> String {
    let start_index = lines.start().to_index();
    let line_count = lines.end().to_index() - start_index + 1;

    source
        .lines()
        .skip(start_index)
        .take(line_count)
        .collect::<Vec<&str>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::tree::Grammar;
    use crate::test_support::line;
    use std::path::Path;

    fn range(start: usize, end: usize) -> LineRange {
        LineRange::new(line(start), line(end)).expect("テストが渡す範囲は start <= end")
    }

    fn chunk_at(source: &str, location: &str) -> Result<Chunk, ChunkingError> {
        let location: Location = location.parse().expect("テストが渡す位置は解釈できる");
        let tree = SyntaxTree::from_source(source, Grammar::TypeScript)
            .expect("テストが渡すソースは木にできる");

        Chunk::find_enclosing(&location, &tree)
    }

    const FUNCTION_AFTER_A_CONSTANT: &str = r#"const rate = 0.1;

export function applyDiscount(price: number): number {
  const discounted = price * (1 - rate);
  return Math.max(discounted, 0);
}
"#;

    const NESTED_FUNCTIONS: &str = r#"function outer() {
  function inner() {
    return 1;
  }
  return inner;
}
"#;

    const CLOSING_BRACE_IN_A_STRING: &str = r#"function render(name: string): string {
  const close = "}";
  return name + close;
}
"#;

    const CLOSING_BRACE_IN_A_TEMPLATE_LITERAL: &str = r#"function render(name: string): string {
  const close = `}`;
  return name + close;
}
"#;

    const CLOSING_BRACE_IN_A_MULTILINE_TEMPLATE_LITERAL: &str = r#"function render(name: string): string {
  const template = `
}`;
  return name + template;
}
"#;

    const CLOSING_BRACE_IN_A_CONTINUED_STRING: &str = r#"function render(name: string): string {
  const close = "a\
}";
  return name + close;
}
"#;

    const CLOSING_BRACE_IN_A_LINE_COMMENT: &str = r#"function render(name: string): string {
  // 閉じブレース } はコメントの中
  return name;
}
"#;

    const CLOSING_BRACE_IN_A_BLOCK_COMMENT: &str = r#"function render(name: string): string {
  /* } */
  return name;
}
"#;

    const CONSTANT_OUTSIDE_A_FUNCTION: &str = r#"import { Invoice } from "./invoice";

function total(invoice: Invoice): number {
  return invoice.amount;
}

export const rate = 0.1;
"#;

    const UNTERMINATED_FUNCTION: &str = r#"function broken() {
  return 1;
"#;

    const ARROW_FUNCTION: &str = r#"export const applyDiscount = (price: number): number => {
  return price * 0.9;
};
"#;

    const IF_BLOCK_IN_A_FUNCTION: &str = r#"function classify(score: number): string {
  if (score > 0.9) {
    return "high";
  }
  return "low";
}
"#;

    const METHOD_IN_A_CLASS: &str = r#"export class Invoice {
  total(): number {
    return this.amount;
  }
}
"#;

    #[test]
    fn test_chunk_of_a_line_inside_a_function_covers_the_whole_function() {
        let chunk = chunk_at(FUNCTION_AFTER_A_CONSTANT, "a.ts:4").expect("切り出せる");

        assert_eq!(chunk.lines(), range(3, 6));
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_function_keeps_the_source_of_that_range() {
        let chunk = chunk_at(FUNCTION_AFTER_A_CONSTANT, "a.ts:4").expect("切り出せる");

        assert_eq!(
            chunk.source(),
            "export function applyDiscount(price: number): number {\n  \
             const discounted = price * (1 - rate);\n  \
             return Math.max(discounted, 0);\n}"
        );
    }

    #[test]
    fn test_chunk_of_the_header_line_covers_the_whole_function() {
        let chunk = chunk_at(FUNCTION_AFTER_A_CONSTANT, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(3, 6));
    }

    #[test]
    fn test_chunk_of_the_closing_line_covers_the_whole_function() {
        let chunk = chunk_at(FUNCTION_AFTER_A_CONSTANT, "a.ts:6").expect("切り出せる");

        assert_eq!(chunk.lines(), range(3, 6));
    }

    #[test]
    fn test_chunk_keeps_the_path_of_the_location_it_was_asked_for() {
        let chunk =
            chunk_at(FUNCTION_AFTER_A_CONSTANT, "src/billing/discount.ts:4").expect("切り出せる");

        assert_eq!(chunk.path(), Path::new("src/billing/discount.ts"));
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_nested_function_covers_the_inner_one() {
        let chunk = chunk_at(NESTED_FUNCTIONS, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(2, 4));
    }

    #[test]
    fn test_chunk_of_a_line_after_a_nested_function_covers_the_outer_one() {
        // 上に向かって最初に当たるヘッダは内側の関数だが、その範囲は 5 行目を含まない。
        // 直前のヘッダで打ち切ると、外側の関数を取り逃がす
        let chunk = chunk_at(NESTED_FUNCTIONS, "a.ts:5").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 6));
    }

    #[test]
    fn test_chunk_with_a_closing_brace_in_a_string_does_not_end_at_that_line() {
        let chunk = chunk_at(CLOSING_BRACE_IN_A_STRING, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 4));
    }

    #[test]
    fn test_chunk_with_a_closing_brace_in_a_template_literal_does_not_end_at_that_line() {
        // 引用符はシングル・ダブル・バッククォートの 3 つ。バッククォートが抜けると
        // テンプレートリテラルの中の `}` を本体の終わりと数える
        let chunk = chunk_at(CLOSING_BRACE_IN_A_TEMPLATE_LITERAL, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 4));
    }

    #[test]
    fn test_chunk_with_a_closing_brace_in_a_multiline_template_literal_does_not_end_at_that_line() {
        // 行をまたげる引用符はバッククォートだけ。行末で文字列を打ち切ると
        // 次の行の `}` を本体の終わりと数える
        let chunk =
            chunk_at(CLOSING_BRACE_IN_A_MULTILINE_TEMPLATE_LITERAL, "a.ts:4").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 5));
    }

    #[test]
    fn test_chunk_with_a_closing_brace_in_a_continued_string_does_not_end_at_that_line() {
        // 行末の `\` は行継続で、文字列は次の行へ続く。そこで文字列を打ち切ると
        // 次の行の `}` を本体の終わりと数えてしまう
        let chunk = chunk_at(CLOSING_BRACE_IN_A_CONTINUED_STRING, "a.ts:4").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 5));
    }

    #[test]
    fn test_chunk_with_a_closing_brace_in_a_line_comment_does_not_end_at_that_line() {
        let chunk = chunk_at(CLOSING_BRACE_IN_A_LINE_COMMENT, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 4));
    }

    #[test]
    fn test_chunk_with_a_closing_brace_in_a_block_comment_does_not_end_at_that_line() {
        let chunk = chunk_at(CLOSING_BRACE_IN_A_BLOCK_COMMENT, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 4));
    }

    #[test]
    fn test_chunk_of_an_arrow_function_covers_the_whole_function() {
        let chunk = chunk_at(ARROW_FUNCTION, "a.ts:2").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 3));
    }

    #[test]
    fn test_chunk_of_a_line_inside_an_if_block_covers_the_enclosing_function() {
        // `if (score > 0.9) {` もブレースで終わる行なので、除外しないとここが
        // 関数の始まりに見える
        let chunk = chunk_at(IF_BLOCK_IN_A_FUNCTION, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 6));
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_method_covers_the_method_not_the_class() {
        let chunk = chunk_at(METHOD_IN_A_CLASS, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(2, 4));
    }

    fn swift_chunk_at(source: &str, location: &str) -> Result<Chunk, ChunkingError> {
        let location: Location = location.parse().expect("テストが渡す位置は解釈できる");
        let tree = SyntaxTree::from_source(source, Grammar::Swift)
            .expect("テストが渡すソースは木にできる");

        Chunk::find_enclosing(&location, &tree)
    }

    fn swift_chunks_of(source: &str, test_functions: TestFunctions) -> FileChunks {
        let tree = SyntaxTree::from_source(source, Grammar::Swift)
            .expect("テストが渡すソースは木にできる");

        FileChunks::from_tree(&tree, Path::new("Sources/A.swift"), test_functions)
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_swift_function_covers_the_whole_function() {
        let source = "func applyDiscount(price: Double) -> Double {\n    let rate = 0.1\n    return price * (1 - rate)\n}\n";

        let chunk = swift_chunk_at(source, "a.swift:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 4));
    }

    /// 自由関数・メソッド・`init`・`deinit` と、チャンクにならない protocol の要求とクロージャ。
    const SWIFT_FUNCTIONS_AND_NON_CHUNKS: &str = r#"func total(values: [Int]) -> Int {
    values.reduce(0, +)
}

struct Cart {
    init(items: [Int]) {
        self.items = items
    }

    func count() -> Int {
        items.count
    }
}

final class Session {
    deinit {
        close()
    }
}

protocol Pricing {
    func price(of item: Int) -> Int
    init(name: String)
}

let doubled = { (value: Int) -> Int in
    value * 2
}
"#;

    #[test]
    fn test_file_chunks_of_swift_cut_out_free_functions_methods_initializers_and_deinitializers() {
        // 対照として protocol の要求（22・23 行目。`init` の要求も本体を持たない）と
        // クロージャ（26 行目）を同じソースに置く
        let file_chunks = swift_chunks_of(SWIFT_FUNCTIONS_AND_NON_CHUNKS, TestFunctions::Included);

        assert_eq!(start_lines_of(&file_chunks), vec![1, 6, 10, 16]);
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_swift_closure_falls_back_to_no_enclosing_function() {
        // クロージャはチャンクにしないので、囲む関数が無ければ切り出さない
        let result = swift_chunk_at(SWIFT_FUNCTIONS_AND_NON_CHUNKS, "a.swift:27");

        assert_eq!(result, Err(ChunkingError::NoEnclosingFunction));
    }

    #[test]
    fn test_chunk_of_a_swift_function_points_at_its_own_name() {
        let chunk =
            swift_chunk_at(SWIFT_FUNCTIONS_AND_NON_CHUNKS, "a.swift:11").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((10, 9)));
    }

    #[test]
    fn test_chunk_of_a_swift_initializer_points_at_the_init_keyword() {
        // `init` には名前のノードが無い。尋ねない（`None`）にすると Stage 2 で測れない側へ倒れる
        let chunk =
            swift_chunk_at(SWIFT_FUNCTIONS_AND_NON_CHUNKS, "a.swift:7").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((6, 4)));
    }

    #[test]
    fn test_chunk_of_a_swift_deinitializer_points_at_the_deinit_keyword() {
        let chunk =
            swift_chunk_at(SWIFT_FUNCTIONS_AND_NON_CHUNKS, "a.swift:17").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((16, 4)));
    }

    /// そのチャンクの、注釈を省ける位置それぞれの注釈の有無。
    fn swift_annotated_positions_of(source: &str, location: &str) -> AnnotatedPositions {
        swift_chunk_at(source, location)
            .expect("切り出せる")
            .annotated_positions()
            .clone()
    }

    #[test]
    fn test_a_swift_function_omitting_its_return_type_omits_its_value_type() {
        // 対照は戻り値を書いた同じ形の関数（次のテスト）
        let source = "func log(message: String, level: Int) {\n    print(message)\n}\n";

        assert_eq!(
            swift_annotated_positions_of(source, "a.swift:2"),
            AnnotatedPositions::Declared {
                value_type: TypeAnnotation::Omitted,
                parameters: vec![TypeAnnotation::Written, TypeAnnotation::Written],
            }
        );
    }

    #[test]
    fn test_a_swift_function_writing_its_return_type_writes_its_value_type() {
        let source = "func log(message: String, level: Int) -> Bool {\n    true\n}\n";

        assert_eq!(
            swift_annotated_positions_of(source, "a.swift:2"),
            AnnotatedPositions::Declared {
                value_type: TypeAnnotation::Written,
                parameters: vec![TypeAnnotation::Written, TypeAnnotation::Written],
            }
        );
    }

    #[test]
    fn test_a_swift_parameter_with_a_default_value_still_writes_its_annotation() {
        // Swift の引数は既定値を書いても型を省けない。TypeScript と違って省かれた側へ倒さない
        let source = "func pad(_ text: String, width: Int = 8) -> String {\n    text\n}\n";

        assert_eq!(
            swift_annotated_positions_of(source, "a.swift:2"),
            AnnotatedPositions::Declared {
                value_type: TypeAnnotation::Written,
                parameters: vec![TypeAnnotation::Written, TypeAnnotation::Written],
            }
        );
    }

    #[test]
    fn test_a_swift_initializer_writes_its_value_type() {
        // `init` は戻り値を注釈できない。囲む型の宣言が値の型を書いているので「書かれている」
        assert_eq!(
            swift_annotated_positions_of(SWIFT_FUNCTIONS_AND_NON_CHUNKS, "a.swift:7"),
            AnnotatedPositions::Declared {
                value_type: TypeAnnotation::Written,
                parameters: vec![TypeAnnotation::Written],
            }
        );
    }

    /// Swift Testing と XCTest の印が付いた関数と、印の付かない対照。
    const SWIFT_TESTS_AND_CONTROLS: &str = r#"import Testing
import XCTest

@MainActor @Test func totalIsTheSum() {
    #expect(total(values: [1, 2]) == 3)
}

@Testing.Test("qualified") func totalOfNothingIsZero() {
    #expect(total(values: []) == 0)
}

final class CartTests: XCTestCase {
    func testCountOfTwoItems() {
        XCTAssertEqual(Cart(items: [1, 2]).count(), 2)
    }

    func makeCart() -> Cart {
        Cart(items: [1, 2])
    }

    func testable(count: Int) -> Bool {
        count > 0
    }
}

final class QualifiedTests: XCTest.XCTestCase {
    func testQualified() {
        XCTAssertTrue(true)
    }
}

final class Scheduler {
    func testConnection() -> Bool {
        true
    }
}

func testable(value: Int) -> Bool {
    value > 0
}
"#;

    #[test]
    fn test_file_chunks_excluding_swift_tests_leave_out_marked_functions_and_keep_the_rest() {
        // 対照: XCTestCase の中でも `test` で始まらないメソッド（17 行目）と引数を取る
        // `func test…`（21 行目。XCTest は走らせない）、XCTestCase を継承しないクラスの
        // `func test…`（33 行目）、`test` で始まる自由関数（38 行目）
        let file_chunks = swift_chunks_of(SWIFT_TESTS_AND_CONTROLS, TestFunctions::Excluded);

        assert_eq!(start_lines_of(&file_chunks), vec![17, 21, 33, 38]);
        assert_eq!(file_chunks.excluded_test_function_count(), 4);
    }

    #[test]
    fn test_file_chunks_including_swift_tests_keep_marked_functions() {
        let file_chunks = swift_chunks_of(SWIFT_TESTS_AND_CONTROLS, TestFunctions::Included);

        assert_eq!(
            start_lines_of(&file_chunks),
            vec![4, 8, 13, 17, 21, 27, 33, 38]
        );
        assert_eq!(file_chunks.excluded_test_function_count(), 0);
    }

    #[test]
    fn test_file_chunks_exclude_only_parameterless_test_methods_directly_in_a_known_extension() {
        let source = r#"extension CartTests {
    func testOrder() throws {
        func testLocal() { print("local") }
        testLocal()
    }
    func testHelper(value: Int) { print(value) }
    func makeCart() { print("helper") }
}
final class CartTests: XCTest.XCTestCase {}
final class DerivedCartTests: CartTests {}
extension DerivedCartTests {
    func testDerived() { print("indirect") }
}
extension UnknownTests {
    func testUnknown() { print("unknown") }
}
enum Fixtures {
    final class UnknownTests: XCTestCase {}
}
"#;
        let file_chunks = swift_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(file_chunks.excluded_test_function_count(), 1);
        assert_eq!(start_lines_of(&file_chunks), vec![3, 6, 7, 12, 15]);
    }

    #[test]
    fn test_file_chunks_do_not_match_a_qualified_or_specialized_swift_extension_by_its_leaf_name() {
        let source = r#"final class CartTests: XCTestCase {}
extension CartTests {
    func testDirect() { print("direct") }
}
extension OtherModule.CartTests {
    func testQualified() { print("qualified") }
}
extension CartTests<Int> {
    func testSpecialized() { print("specialized") }
}
"#;
        let file_chunks = swift_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(file_chunks.excluded_test_function_count(), 1);
        assert_eq!(start_lines_of(&file_chunks), vec![6, 9]);
    }

    #[test]
    fn test_file_chunks_exclude_a_swift_extension_test_when_only_the_declaration_uses_backticks() {
        let source = r#"final class `CartTests`: XCTestCase {}
extension CartTests {
    func testCart() { print("test") }
    func makeCart() { print("helper") }
}
"#;
        let file_chunks = swift_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(file_chunks.excluded_test_function_count(), 1);
        assert_eq!(start_lines_of(&file_chunks), vec![4]);
    }

    #[test]
    fn test_file_chunks_keep_swift_extension_tests_when_another_type_declaration_has_the_same_name()
    {
        let extension = r#"extension CartTests {
    func testCart() { print("ambiguous") }
}
extension OrderTests {
    func testOrder() { print("unambiguous") }
}
"#;
        let declarations =
            "final class CartTests: XCTestCase {}\nfinal class OrderTests: XCTestCase {}";
        for other in [
            "struct CartTests {}",
            "enum CartTests {}",
            "actor CartTests {}",
            "protocol CartTests {}",
            "typealias CartTests = OtherType",
            "final class CartTests: XCTestCase {}",
        ] {
            for sources in [[declarations, other], [other, declarations]] {
                let mut test_classes = SwiftTestClasses::default();
                for (source, path) in sources.into_iter().zip(["A.swift", "B.swift"]) {
                    let tree = SyntaxTree::from_source(source, Grammar::Swift)
                        .expect("テストが渡す型宣言は木にできる");
                    test_classes.record_declarations_in(&tree, Path::new(path));
                }
                let tree = SyntaxTree::from_source(extension, Grammar::Swift)
                    .expect("テストが渡す extension は木にできる");
                let chunks = FileChunks::from_tree_with_test_classes(
                    &tree,
                    Path::new("Extensions.swift"),
                    TestFunctions::Excluded,
                    &test_classes,
                );

                assert_eq!(chunks.excluded_test_function_count(), 1, "{sources:?}");
                assert_eq!(start_lines_of(&chunks), vec![2], "{sources:?}");
            }
        }
    }

    #[test]
    fn test_file_chunks_only_match_file_private_xctest_classes_in_the_declaring_file() {
        let extension = "extension CartTests {\n    func testCart() { print(\"test\") }\n}\n";
        for visibility in ["private", "fileprivate"] {
            let declaration = format!("{visibility} final class CartTests: XCTestCase {{}}\n");
            let tree = SyntaxTree::from_source(&declaration, Grammar::Swift)
                .expect("テストが渡す型宣言は木にできる");
            let mut test_classes = SwiftTestClasses::default();
            test_classes.record_declarations_in(&tree, Path::new("Declaration.swift"));
            let other_tree = SyntaxTree::from_source(extension, Grammar::Swift)
                .expect("テストが渡す extension は木にできる");
            let other_chunks = FileChunks::from_tree_with_test_classes(
                &other_tree,
                Path::new("Extension.swift"),
                TestFunctions::Excluded,
                &test_classes,
            );
            assert_eq!(start_lines_of(&other_chunks), vec![2], "{visibility}");

            let same_file = format!("{declaration}{extension}");
            let same_chunks = swift_chunks_of(&same_file, TestFunctions::Excluded);
            assert_eq!(
                same_chunks.excluded_test_function_count(),
                1,
                "{visibility}"
            );
        }
    }

    #[test]
    fn test_chunk_of_a_line_outside_every_function_returns_no_enclosing_function() {
        // 同じソースに関数を 1 つ置いてある。「上に関数がある」だけで切り出すと通ってしまう
        let result = chunk_at(CONSTANT_OUTSIDE_A_FUNCTION, "a.ts:7");

        assert_eq!(result, Err(ChunkingError::NoEnclosingFunction));
    }

    #[test]
    fn test_chunk_of_a_line_beyond_the_source_returns_line_beyond_source() {
        let result = chunk_at(CONSTANT_OUTSIDE_A_FUNCTION, "a.ts:100");

        assert_eq!(
            result,
            Err(ChunkingError::LineBeyondSource { total_lines: 7 })
        );
    }

    #[test]
    fn test_chunk_of_a_function_that_never_closes_returns_unparsable_function() {
        let result = chunk_at(UNTERMINATED_FUNCTION, "a.ts:2");

        assert_eq!(
            result,
            Err(ChunkingError::UnparsableFunction { start: line(1) })
        );
    }

    #[test]
    fn test_chunk_of_a_function_next_to_a_broken_one_is_still_taken() {
        // 対照は上のテスト。壊れているのが別の関数なら切り出しは止まらない。
        // 木全体のエラーを見ていると、ここで NoEnclosingFunction に落ちる
        let broken_then_sound = r#"function broken(: {
}

export function sound(value: number): number {
  return value;
}
"#;

        let chunk = chunk_at(broken_then_sound, "a.ts:5").expect("壊れていない側は切り出せる");

        assert_eq!(chunk.lines(), range(4, 6));
    }

    #[test]
    fn test_chunk_of_a_function_with_a_multiline_signature_covers_the_whole_function() {
        // 行を 1 本ずつ見る切り出しでは、`): number {` だけの行を関数の始まりと
        // 読めず、この形を丸ごと取り逃がしていた
        let multiline_signature = r#"export function applyDiscount(
  price: number,
  rate: number,
): number {
  return price * (1 - rate);
}
"#;

        let chunk = chunk_at(multiline_signature, "a.ts:5").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 6));
    }

    #[test]
    fn test_chunk_of_a_line_inside_an_object_method_covers_the_method() {
        let object_with_a_method = r#"export const handlers = {
  run(value: number): number {
    return value;
  },
};
"#;

        let chunk = chunk_at(object_with_a_method, "a.ts:3").expect("切り出せる");

        assert_eq!(chunk.lines(), range(2, 4));
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_function_expression_covers_that_function() {
        let function_expression = r#"export const applyDiscount = function (price: number): number {
  return price * 0.9;
};
"#;

        let chunk = chunk_at(function_expression, "a.ts:2").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 3));
    }

    #[test]
    fn test_chunk_of_an_arrow_function_without_a_body_block_covers_that_function() {
        // ブレースで終わらない行なので、行の見た目で判断する切り出しでは拾えなかった
        let expression_bodied_arrow = r#"export const double = (value: number): number => value * 2;
"#;

        let chunk = chunk_at(expression_bodied_arrow, "a.ts:1").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 1));
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_generator_function_covers_that_function() {
        let generator = r#"export async function* pages(total: number): AsyncGenerator<number> {
  yield total;
}
"#;

        let chunk = chunk_at(generator, "a.ts:2").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 3));
    }

    #[test]
    fn test_chunk_of_a_line_inside_a_generator_function_expression_covers_that_function() {
        // 名前の付いたジェネレータとは別のノード種別になる（宣言と式で分かれている）
        let generator_expression = r#"export const pages = function* (total: number) {
  yield total;
};
"#;

        let chunk = chunk_at(generator_expression, "a.ts:2").expect("切り出せる");

        assert_eq!(chunk.lines(), range(1, 3));
    }

    #[test]
    fn test_chunk_of_a_line_inside_an_arrow_nested_in_a_function_covers_the_arrow() {
        // 外側の関数も指定行を含む。内側を選べていないと 1-3 行目が返る
        let arrow_inside_a_function = r#"export function makeAdder(a: number) {
  return (b: number) => a + b;
}
"#;

        let chunk = chunk_at(arrow_inside_a_function, "a.ts:2").expect("切り出せる");

        assert_eq!(chunk.lines(), range(2, 2));
    }

    fn chunks_at(source: &str, path: &str) -> FileChunks {
        let tree = SyntaxTree::from_source(source, Grammar::TypeScript)
            .expect("テストが渡すソースは木にできる");

        FileChunks::from_tree(&tree, Path::new(path), TestFunctions::Excluded)
    }

    #[test]
    fn test_file_chunks_excluding_typescript_tests_keep_nested_helpers() {
        let source = "function production() {}\n\
describe('suite', () => {\n\
  function helper() {}\n\
  it('case', function () {\n\
    const nested = () => 1;\n\
  });\n\
});\n\
test('case', async () => {});\n";

        let chunks = chunks_at(source, "a.test.ts");

        assert_eq!(start_lines_of(&chunks), vec![1, 3, 5]);
        assert_eq!(chunks.excluded_test_function_count(), 3);
    }

    #[test]
    fn test_file_chunks_including_typescript_tests_restore_callbacks() {
        let source = "function helper() {}\nit('case', () => {});";
        let tree = SyntaxTree::from_source(source, Grammar::TypeScript).unwrap();
        let chunks = FileChunks::from_tree(&tree, Path::new("a.spec.ts"), TestFunctions::Included);

        assert_eq!(start_lines_of(&chunks), vec![1, 2]);
        assert_eq!(chunks.excluded_test_function_count(), 0);
    }

    #[test]
    fn test_file_chunks_excluding_typescript_tests_recognize_modifiers() {
        for callee in [
            "describe.only",
            "describe.skip",
            "it.only",
            "it.skip",
            "test.only",
            "test.skip",
        ] {
            let source = format!("function helper() {{}}\n{callee}('case', () => {{}});");
            let chunks = chunks_at(&source, "ordinary.ts");

            assert_eq!(start_lines_of(&chunks), vec![1], "{callee}");
            assert_eq!(chunks.excluded_test_function_count(), 1, "{callee}");
        }
    }

    #[test]
    fn test_file_chunks_excluding_typescript_tests_recognize_wrapped_callbacks() {
        for callback in [
            "(() => {})",
            "(() => {}) as Handler",
            "(() => {}) satisfies Handler",
            "<Handler>(() => {})",
            "(() => {})!",
        ] {
            let source = format!("function helper() {{}}\nit('case', /* callback */ {callback});");
            let chunks = chunks_at(&source, "a.ts");

            assert_eq!(start_lines_of(&chunks), vec![1], "{callback}");
            assert_eq!(chunks.excluded_test_function_count(), 1, "{callback}");
        }
    }

    #[test]
    fn test_file_chunks_excluding_typescript_tests_keep_unrecognized_calls() {
        for call in [
            "run('case', () => {})",
            "api.test('case', () => {})",
            "test.each([])('case', () => {})",
            "it.only.skip('case', () => {})",
            "it.concurrent('case', () => {})",
            "(it)('case', () => {})",
            "it(() => {}, handler)",
            "it('case', handler, () => {})",
            "it(...args, () => {})",
            "it('case', wrap(() => {}))",
            "it('case', function* () {})",
            "new test('case', () => {})",
        ] {
            let source = format!("function helper() {{}}\n{call};\nit('known', () => {{}});");
            let chunks = chunks_at(&source, "a.test.ts");

            assert_eq!(start_lines_of(&chunks), vec![1, 2], "{call}");
            assert_eq!(chunks.excluded_test_function_count(), 1, "{call}");
        }
    }

    #[test]
    fn test_file_chunks_excluding_typescript_tests_do_not_filter_by_file_name() {
        for path in [
            "a.test.ts",
            "a.spec.ts",
            "a-spec.ts",
            "__tests__/a.ts",
            "a.test.mts",
            "a.spec.cts",
        ] {
            let chunks = chunks_at("function helper() {}\nit('case', () => {});", path);

            assert_eq!(start_lines_of(&chunks), vec![1], "{path}");
            assert_eq!(chunks.excluded_test_function_count(), 1, "{path}");
        }
    }

    #[test]
    fn test_file_chunks_excluding_tsx_tests_keep_components() {
        let source =
            "const Component = () => <div />;\nit('case', () => { render(<Component />); });";
        let tree = SyntaxTree::from_source(source, Grammar::Tsx).unwrap();
        let chunks = FileChunks::from_tree(&tree, Path::new("a.test.tsx"), TestFunctions::Excluded);

        assert_eq!(start_lines_of(&chunks), vec![1]);
        assert_eq!(chunks.excluded_test_function_count(), 1);
        assert!(chunks.unparsable_starts().is_empty());
    }

    #[test]
    fn test_file_chunks_excluding_typescript_tests_count_broken_callbacks_as_excluded() {
        let source = "function helper() {}\nit('case', () => { const value = ; });";
        let tree = SyntaxTree::from_source(source, Grammar::TypeScript).unwrap();
        let path = Path::new("a.test.ts");
        let excluded = FileChunks::from_tree(&tree, path, TestFunctions::Excluded);
        let included = FileChunks::from_tree(&tree, path, TestFunctions::Included);

        assert_eq!(start_lines_of(&excluded), vec![1]);
        assert_eq!(excluded.excluded_test_function_count(), 1);
        assert!(excluded.unparsable_starts().is_empty());
        assert_eq!(included.unparsable_starts(), &[LineNumber::from_index(1)]);
    }

    #[test]
    fn test_chunk_at_typescript_test_callback_is_still_available_for_compare() {
        let source = "it('case', () => {\n  assert(true);\n});";
        let chunk = chunk_at(source, "a.test.ts:2").unwrap();

        assert_eq!(chunk.lines(), range(1, 3));
        assert_eq!(chunk.source(), source);
    }

    fn rust_chunks_of(source: &str, test_functions: TestFunctions) -> FileChunks {
        let tree =
            SyntaxTree::from_source(source, Grammar::Rust).expect("テストが渡すソースは木にできる");

        FileChunks::from_tree(&tree, Path::new("src/a.rs"), test_functions)
    }

    fn start_lines_of(file_chunks: &FileChunks) -> Vec<usize> {
        file_chunks
            .chunks()
            .iter()
            .map(|chunk| chunk.lines().start().get())
            .collect()
    }

    /// 本番の関数 1 つと、テストモジュールの中のヘルパー 1 つと `#[test]` 関数 1 つ。
    const PRODUCTION_HELPER_AND_TEST: &str = r#"pub fn total(values: &[u32]) -> u32 {
    values.iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values_of() -> Vec<u32> {
        vec![1, 2]
    }

    #[test]
    fn test_total_of_two_values_is_their_sum() {
        assert_eq!(total(&values_of()), 3);
    }
}
"#;

    #[test]
    fn test_file_chunks_excluding_test_functions_leave_out_a_function_marked_test() {
        // 対照として本番の関数を同じソースに置く。外れるのは `#[test]` の付いた側だけ
        let file_chunks = rust_chunks_of(PRODUCTION_HELPER_AND_TEST, TestFunctions::Excluded);

        assert!(
            !start_lines_of(&file_chunks).contains(&14),
            "`#[test]` 関数はチャンクにしない"
        );
        assert!(start_lines_of(&file_chunks).contains(&1));
    }

    #[test]
    fn test_file_chunks_excluding_test_functions_keep_a_helper_inside_the_test_module() {
        // テストモジュールの中でも `#[test]` の付かない関数は、別のテストモジュールの
        // 同じヘルパーと比べたいので残す
        let file_chunks = rust_chunks_of(PRODUCTION_HELPER_AND_TEST, TestFunctions::Excluded);

        assert_eq!(start_lines_of(&file_chunks), vec![1, 9]);
    }

    #[test]
    fn test_file_chunks_including_test_functions_keep_a_function_marked_test() {
        let file_chunks = rust_chunks_of(PRODUCTION_HELPER_AND_TEST, TestFunctions::Included);

        assert_eq!(start_lines_of(&file_chunks), vec![1, 9, 14]);
    }

    #[test]
    fn test_file_chunks_excluding_test_functions_count_the_functions_they_left_out() {
        let file_chunks = rust_chunks_of(PRODUCTION_HELPER_AND_TEST, TestFunctions::Excluded);

        assert_eq!(file_chunks.excluded_test_function_count(), 1);
    }

    #[test]
    fn test_file_chunks_including_test_functions_count_nothing_as_left_out() {
        let file_chunks = rust_chunks_of(PRODUCTION_HELPER_AND_TEST, TestFunctions::Included);

        assert_eq!(file_chunks.excluded_test_function_count(), 0);
    }

    #[test]
    fn test_file_chunks_excluding_test_functions_leave_out_a_function_marked_with_a_scoped_test_attribute()
     {
        let async_test = r#"fn plain() -> u32 {
    1
}

#[tokio::test]
async fn test_async() {
    assert_eq!(plain(), 1);
}
"#;

        let file_chunks = rust_chunks_of(async_test, TestFunctions::Excluded);

        assert_eq!(start_lines_of(&file_chunks), vec![1]);
    }

    #[test]
    fn test_file_chunks_excluding_test_functions_leave_out_a_test_whose_test_attribute_is_not_the_nearest()
     {
        // `#[test]` の後ろに別の属性とコメントが挟まっても、同じ関数に付いた属性
        let with_other_attributes = r#"fn plain() -> u32 {
    1
}

#[test]
#[should_panic]
// 落ちることを確かめる
fn test_panics() {
    panic!("boom");
}
"#;

        let file_chunks = rust_chunks_of(with_other_attributes, TestFunctions::Excluded);

        assert_eq!(start_lines_of(&file_chunks), vec![1]);
    }

    #[test]
    fn test_file_chunks_excluding_test_functions_keep_a_function_whose_attribute_only_mentions_test()
     {
        // `#[cfg(test)]` はテストのときだけ入る関数で、テストそのものではない
        let test_only_helper = r#"#[cfg(test)]
fn fixture() -> u32 {
    1
}
"#;

        let file_chunks = rust_chunks_of(test_only_helper, TestFunctions::Excluded);

        assert_eq!(start_lines_of(&file_chunks), vec![2]);
    }

    #[test]
    fn test_file_chunks_excluding_test_functions_keep_a_function_after_a_test_function() {
        // 属性は直前の兄弟として並ぶので、前の関数に付いた `#[test]` を後ろの関数の
        // ものと取り違えない
        let test_then_plain = r#"#[test]
fn test_first() {
    assert!(true);
}

fn plain() -> u32 {
    1
}
"#;

        let file_chunks = rust_chunks_of(test_then_plain, TestFunctions::Excluded);

        assert_eq!(start_lines_of(&file_chunks), vec![6]);
    }

    #[test]
    fn test_file_chunks_from_a_file_with_two_functions_keeps_both_in_source_order() {
        let two_functions = r#"export function first(value: number): number {
  return value;
}

export function second(value: number): number {
  return value + 1;
}
"#;

        let file_chunks = chunks_at(two_functions, "src/a.ts");

        let ranges: Vec<LineRange> = file_chunks.chunks().iter().map(Chunk::lines).collect();
        assert_eq!(ranges, vec![range(1, 3), range(5, 7)]);
    }

    #[test]
    fn test_file_chunks_from_a_file_with_a_nested_function_keeps_the_outer_and_the_inner() {
        // 別のファイルに同じ形のアロー関数があれば見つけたいので、入れ子の内側も
        // 1 つのチャンクとして返す
        let file_chunks = chunks_at(NESTED_FUNCTIONS, "src/a.ts");

        let ranges: Vec<LineRange> = file_chunks.chunks().iter().map(Chunk::lines).collect();
        assert_eq!(ranges, vec![range(1, 6), range(2, 4)]);
    }

    #[test]
    fn test_file_chunks_from_a_file_without_any_function_keeps_nothing() {
        let only_a_constant = "export const rate = 0.1;\n";

        let file_chunks = chunks_at(only_a_constant, "src/a.ts");

        assert!(file_chunks.chunks().is_empty());
    }

    #[test]
    fn test_file_chunks_from_a_file_gives_every_chunk_the_path_it_was_asked_for() {
        let file_chunks = chunks_at(FUNCTION_AFTER_A_CONSTANT, "src/billing/discount.ts");

        let paths: Vec<&Path> = file_chunks.chunks().iter().map(Chunk::path).collect();
        assert_eq!(paths, vec![Path::new("src/billing/discount.ts")]);
    }

    #[test]
    fn test_file_chunks_from_a_file_with_an_import_gives_every_chunk_that_dependency() {
        let file_chunks = chunks_at(CONSTANT_OUTSIDE_A_FUNCTION, "src/billing/invoice.ts");

        let dependencies: Vec<Result<&ImportSet, ImportsUnavailable>> =
            file_chunks.chunks().iter().map(Chunk::imports).collect();
        assert!(
            dependencies.iter().all(Result::is_ok),
            "import はファイル全体から採るので、そのファイルのチャンクすべてが持つ"
        );
    }

    #[test]
    fn test_file_chunks_from_a_file_reports_the_start_of_a_function_it_could_not_parse() {
        // 対照として壊れていない関数を同じソースに置く。壊れた側だけが
        // チャンクから外れて、始まりの行として残る
        let sound_then_broken = r#"export function sound(value: number): number {
  return value;
}

function broken() {
  return 1;
"#;

        let file_chunks = chunks_at(sound_then_broken, "src/a.ts");

        let ranges: Vec<LineRange> = file_chunks.chunks().iter().map(Chunk::lines).collect();
        assert_eq!(ranges, vec![range(1, 3)], "壊れた関数はチャンクにしない");
        assert_eq!(
            file_chunks.unparsable_starts(),
            [line(5)],
            "飛ばしたことが始まりの行として残る"
        );
    }

    /// 名前の位置を、行と列で読める形にする。
    fn name_position_of_chunk(chunk: &Chunk) -> Option<(usize, usize)> {
        chunk
            .name_position()
            .map(|position| (position.line().get(), position.character()))
    }

    #[test]
    fn test_chunk_of_a_function_declaration_points_at_its_own_name() {
        // 先頭（`export` の上）ではなく識別子を指す。位置を指す問い合わせは
        // 識別子の上でしか答えない
        let chunk = chunk_at(FUNCTION_AFTER_A_CONSTANT, "a.ts:3").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((3, 16)));
    }

    #[test]
    fn test_chunk_of_an_arrow_function_points_at_the_name_it_is_assigned_to() {
        // アロー関数は自分の名前を持たない。先頭（`(` の上）を指しても答えは返らない
        let assigned_arrow = "export const format = (value: string): string => value;\n";

        let chunk = chunk_at(assigned_arrow, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_of_a_named_function_expression_points_at_the_function_name() {
        // 両方の名前がある形。代入先を指すと変数に書かれた型のほうを見ることになる
        let named_function_expression = "const named = function inner(value: string): string {\n\
                                         \x20 return value;\n\
                                         };\n";

        let chunk = chunk_at(named_function_expression, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 23)));
    }

    #[test]
    fn test_chunk_of_a_method_points_at_the_method_name() {
        let class_with_a_method = "export class Cart {\n\
                                   \x20 total(items: number[]): number {\n\
                                   \x20   return items.length;\n\
                                   \x20 }\n\
                                   }\n";

        let chunk = chunk_at(class_with_a_method, "a.ts:2").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((2, 2)));
    }

    #[test]
    fn test_chunk_of_an_anonymous_callback_has_no_name_position() {
        // 対照として同じソースに名前のある関数を 1 つ置く。名前が無いものだけが
        // None になり、「そもそもチャンクが 1 つも無い」で通ってしまわないようにする
        let named_then_anonymous = "export function doubled(values: number[]): number[] {\n\
                                    \x20 return values.map((value) => value * 2);\n\
                                    }\n";

        let file_chunks = chunks_at(named_then_anonymous, "a.ts");

        let positions: Vec<Option<(usize, usize)>> = file_chunks
            .chunks()
            .iter()
            .map(name_position_of_chunk)
            .collect();
        assert_eq!(
            positions,
            vec![Some((1, 16)), None],
            "無名のコールバックだけが名前の位置を持たない"
        );
    }

    #[test]
    fn test_chunk_wrapped_in_parentheses_points_at_the_name_it_is_assigned_to() {
        // 括弧はアロー関数と代入先の間に挟まるだけで、名前を変えない
        let parenthesized = "export const wrapped = ((value: string): string => value);\n";

        let chunk = chunk_at(parenthesized, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_asserted_with_as_points_at_the_name_it_is_assigned_to() {
        let asserted = "export const asserted = ((value: string): string => value) as (v: string) => string;\n";

        let chunk = chunk_at(asserted, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_checked_with_satisfies_points_at_the_name_it_is_assigned_to() {
        let checked = "export const checked = ((value: string): string => value) satisfies (v: string) => string;\n";

        let chunk = chunk_at(checked, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_asserted_as_non_null_points_at_the_name_it_is_assigned_to() {
        let non_null = "export const nonNull = ((value: string): string => value)!;\n";

        let chunk = chunk_at(non_null, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_asserted_with_angle_brackets_points_at_the_name_it_is_assigned_to() {
        // `<T>value` 形の型アサーション。TSX の grammar では JSX の開始タグになるので
        // TypeScript の grammar でしか現れない
        let angled =
            "export const angled = <(v: string) => string>((value: string): string => value);\n";

        let chunk = chunk_at(angled, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_instantiated_with_type_arguments_points_at_the_name_it_is_assigned_to() {
        let instantiated = "export const instantiated = (<T>(value: T): T => value)<string>;\n";

        let chunk = chunk_at(instantiated, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_wrapped_in_stacked_wrappers_points_at_the_name_it_is_assigned_to() {
        // 包みは重なる。1 段だけ抜ける形だと、ここで止まって名前が取れない
        let stacked = "export const stacked = (((value: string): string => value) as (v: string) => string)!;\n";

        let chunk = chunk_at(stacked, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 13)));
    }

    #[test]
    fn test_chunk_wrapped_before_a_property_assignment_points_at_the_property_name() {
        // 包みを抜けた先が代入。左辺全体ではなくプロパティを指すのは包みが無いときと同じ
        let wrapped_then_assigned =
            "obj.handler = ((value: string): string => value) as (v: string) => string;\n";

        let chunk = chunk_at(wrapped_then_assigned, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 4)));
    }

    #[test]
    fn test_chunk_wrapped_as_an_object_property_points_at_the_property_name() {
        let wrapped_property =
            "export const handlers = { format: ((value: string): string => value)! };\n";

        let chunk = chunk_at(wrapped_property, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 26)));
    }

    #[test]
    fn test_chunk_wrapped_in_a_sequence_expression_has_no_name_position() {
        // 対照として同じソースに包みだけを通した形を 1 件置く。並びになった側だけが
        // 名前を持たない（値になるのは最後の 1 つで、種別だけでは決まらない）
        let wrapped_then_sequenced = "export const wrapped = ((value: string): string => value);\n\
             export const sequenced = (0, (value: string): string => value);\n";

        let file_chunks = chunks_at(wrapped_then_sequenced, "a.ts");

        let positions: Vec<Option<(usize, usize)>> = file_chunks
            .chunks()
            .iter()
            .map(name_position_of_chunk)
            .collect();
        assert_eq!(
            positions,
            vec![Some((1, 13)), None],
            "並びの中のアロー関数だけが名前の位置を持たない"
        );
    }

    #[test]
    fn test_chunk_wrapped_as_a_call_argument_has_no_name_position() {
        // 対照は 1 行目。括弧は同じでも、引数の括弧は値を通す包みではない
        let wrapped_then_passed = "export const wrapped = ((value: string): string => value);\n\
             run(((value: string): string => value));\n";

        let file_chunks = chunks_at(wrapped_then_passed, "a.ts");

        let positions: Vec<Option<(usize, usize)>> = file_chunks
            .chunks()
            .iter()
            .map(name_position_of_chunk)
            .collect();
        assert_eq!(
            positions,
            vec![Some((1, 13)), None],
            "引数として渡されたアロー関数だけが名前の位置を持たない"
        );
    }

    #[test]
    fn test_chunk_assigned_to_a_property_points_at_the_property_name() {
        // 代入なので親に name も key も無い。左辺全体の先頭（`obj`）を指すと
        // 入れ物の型が返るので、プロパティのほうを指す
        let assigned_to_a_property = "obj.handler = (value: string): string => value;\n";

        let chunk = chunk_at(assigned_to_a_property, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 4)));
    }

    #[test]
    fn test_chunk_assigned_to_a_variable_points_at_the_variable_name() {
        // 宣言と代入が別の行に分かれている形。宣言側にチャンクは無い
        let assigned_later = "let later;\n\
                              later = (value: string): string => value;\n";

        let chunk = chunk_at(assigned_later, "a.ts:2").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((2, 0)));
    }

    #[test]
    fn test_chunk_assigned_to_a_computed_key_has_no_name_position() {
        // 対照として同じソースにプロパティへの代入を 1 件置く。添字の側だけが
        // 名前を持たない（`target["key"]` に問い合わせられる識別子は無い）
        let assigned_to_a_property_then_a_key = "obj.handler = (value: string): string => value;\n\
             target[\"keyed\"] = (value: string): string => value;\n";

        let file_chunks = chunks_at(assigned_to_a_property_then_a_key, "a.ts");

        let positions: Vec<Option<(usize, usize)>> = file_chunks
            .chunks()
            .iter()
            .map(name_position_of_chunk)
            .collect();
        assert_eq!(
            positions,
            vec![Some((1, 4)), None],
            "添字への代入だけが名前の位置を持たない"
        );
    }

    #[test]
    fn test_chunk_whose_line_has_non_ascii_before_the_name_counts_the_column_in_utf16() {
        // 名前より手前に非 ASCII がある形。バイトで数えていると列が 32 になり、
        // サーバは名前より後ろを見る
        let non_ascii_before_the_name =
            "const handlers = { \"請求\": 1, format: (value: string): string => value };\n";

        let chunk = chunk_at(non_ascii_before_the_name, "a.ts:1").expect("切り出せる");

        assert_eq!(name_position_of_chunk(&chunk), Some((1, 28)));
    }

    /// そのチャンクのオーバーロード宣言の、名前の位置（行・列）。
    fn overload_positions_of_chunk(chunk: &Chunk) -> Vec<(usize, usize)> {
        chunk
            .overload_declarations()
            .iter()
            .map(|declaration| {
                let position = declaration.name_position();
                (position.line().get(), position.character())
            })
            .collect()
    }

    /// そのチャンクの、値の型の注釈の有無。**外側の型が綴り全体を決める形は
    /// 値の型だけを取り出せない**ので、そのときは「書かれている」を返す。
    fn value_type_of(source: &str, location: &str) -> TypeAnnotation {
        let chunk = chunk_at(source, location).expect("切り出せる");
        let AnnotatedPositions::Declared { value_type, .. } = chunk.annotated_positions() else {
            return TypeAnnotation::Written;
        };

        *value_type
    }

    /// そのチャンクの、引数ごとの注釈の有無。ソースに書かれた順。
    fn parameters_of(source: &str, location: &str) -> Vec<TypeAnnotation> {
        let chunk = chunk_at(source, location).expect("切り出せる");
        let AnnotatedPositions::Declared { parameters, .. } = chunk.annotated_positions() else {
            return Vec::new();
        };

        parameters.clone()
    }

    #[test]
    fn test_a_function_annotating_its_return_type_writes_its_value_type() {
        let annotated = "export function build(x: Amount): Receipt {\n  return x;\n}\n";

        assert_eq!(value_type_of(annotated, "a.ts:1"), TypeAnnotation::Written);
    }

    #[test]
    fn test_a_function_omitting_its_return_type_omits_its_value_type() {
        // 対照は上のテスト。戻り値の注釈を外しただけの違い。hover はここに
        // **推論した型名**を綴るので、その出現を指して尋ねる位置が無い
        let inferred = "export function build(x: Amount) {\n  return x;\n}\n";

        assert_eq!(value_type_of(inferred, "a.ts:1"), TypeAnnotation::Omitted);
    }

    #[test]
    fn test_a_getter_omitting_its_return_type_omits_its_value_type() {
        let inferred = "class Holder {\n  get value() {\n    return 1;\n  }\n}\n";

        assert_eq!(value_type_of(inferred, "a.ts:2"), TypeAnnotation::Omitted);
    }

    #[test]
    fn test_a_setter_annotating_its_parameter_writes_its_value_type() {
        // setter は戻り値を注釈できない。hover が綴るのは受け取る引数の型なので、
        // 戻り値の注釈が無いことを根拠に「省かれている」へ倒すと、
        // **注釈を書いてある setter がまとめて測れない側へ落ちる**
        let annotated = "class Holder {\n  set value(next: Amount) {\n    void next;\n  }\n}\n";

        assert_eq!(value_type_of(annotated, "a.ts:2"), TypeAnnotation::Written);
    }

    #[test]
    fn test_a_setter_with_a_comment_in_its_parameter_list_still_writes_its_value_type() {
        // **コメントも引数リストの名前付きの子になる。** そのまま数えると本数が合わず、
        // 注釈を書いてある setter が「省かれている」側へ落ちる
        let commented =
            "class Holder {\n  set value(/* why */ next: Amount) {\n    void next;\n  }\n}\n";

        assert_eq!(value_type_of(commented, "a.ts:2"), TypeAnnotation::Written);
    }

    #[test]
    fn test_a_setter_omitting_its_parameter_annotation_omits_its_value_type() {
        // 対照は上のテスト。引数の注釈を外しただけの違い
        let inferred = "class Holder {\n  set value(next) {\n    void next;\n  }\n}\n";

        assert_eq!(value_type_of(inferred, "a.ts:2"), TypeAnnotation::Omitted);
    }

    #[test]
    fn test_a_constructor_writes_its_value_type() {
        // コンストラクタも戻り値を注釈できないが、hover が綴るのは囲むクラスの名前で、
        // それは**クラスの宣言に書かれている**（`constructed_class_references_of`）
        let constructor = "class Receipt {\n  constructor(x: Amount) {\n    void x;\n  }\n}\n";

        assert_eq!(
            value_type_of(constructor, "a.ts:2"),
            TypeAnnotation::Written
        );
    }

    #[test]
    fn test_a_parameter_annotating_its_type_is_written() {
        let annotated =
            "export function echo(received: Receipt): Receipt {\n  return received;\n}\n";

        assert_eq!(
            parameters_of(annotated, "a.ts:1"),
            vec![TypeAnnotation::Written]
        );
    }

    #[test]
    fn test_a_parameter_taking_a_default_value_omits_its_annotation() {
        // 対照は上のテスト。**既定値を書くと引数の注釈を省ける**ので、注釈を省ける位置は
        // 値の型 1 つではない。hover はここに推論した型名を綴るが、
        // その綴りはソースのどこにも無い
        let defaulted =
            "export function echo(received = buildLocal()): Receipt {\n  return received;\n}\n";

        assert_eq!(
            parameters_of(defaulted, "a.ts:1"),
            vec![TypeAnnotation::Omitted]
        );
    }

    #[test]
    fn test_parameters_carry_their_own_annotations_in_the_written_order() {
        // **引数ごとに答えが違う。** 1 つにまとめると、注釈を書いてある引数まで
        // 省かれた扱いへ落ちる
        let mixed = "export function pick(a: Amount, b = 0, c: Receipt): Receipt {\n  void a;\n  void b;\n  return c;\n}\n";

        assert_eq!(
            parameters_of(mixed, "a.ts:1"),
            vec![
                TypeAnnotation::Written,
                TypeAnnotation::Omitted,
                TypeAnnotation::Written
            ]
        );
    }

    #[test]
    fn test_an_arrow_function_without_parentheses_counts_its_sole_parameter() {
        // 括弧を省いた形は引数リストのノードを持たない。数を 0 と答えると綴りの側と
        // 揃わず、**どの引数が省いたかを言えない**側の理由が出る
        let bare = "const echo = received => received;\n";

        assert_eq!(parameters_of(bare, "a.ts:1"), vec![TypeAnnotation::Omitted]);
    }

    #[test]
    fn test_an_arrow_function_assigned_to_an_annotated_name_writes_every_position() {
        // 綴り全体が代入先の注釈で決まるので、**引数の数が綴りと揃うとは限らない**。
        // 位置ごとに数えた形で答えると、揃わなかったことを理由に測れない側へ落ちる
        let annotated = "const handler: Handler = (x) => x;\n";

        assert_eq!(
            chunk_at(annotated, "a.ts:1")
                .expect("切り出せる")
                .annotated_positions(),
            &AnnotatedPositions::AllWritten
        );
    }

    #[test]
    fn test_an_arrow_function_assigned_to_an_annotated_name_writes_its_value_type() {
        // hover が返すのは代入先に書かれた注釈そのもの（`chunk` の `name_node_of`）なので、
        // 戻り値の位置にも推論された型名は現れない
        let assigned = "const build: Builder = (x) => x;\n";

        assert_eq!(value_type_of(assigned, "a.ts:1"), TypeAnnotation::Written);
    }

    #[test]
    fn test_an_arrow_function_asserted_by_a_wrapper_writes_its_value_type() {
        let asserted = "const build = ((x) => x) as Builder;\n";

        assert_eq!(value_type_of(asserted, "a.ts:1"), TypeAnnotation::Written);
    }

    #[test]
    fn test_an_arrow_function_only_checked_by_satisfies_omits_its_value_type() {
        // 対照は 1 つ上のテスト。包みを `as` から `satisfies` に替えただけの違い。
        // **`satisfies` は書かれた型と照らし合わせるだけで、推論された型をそのまま残す**
        // （`tsc 5.9.3` で実測）ので、戻り値の位置には推論された型名が現れる
        let checked = "const build = ((x: Amount) => x) satisfies (x: Amount) => unknown;\n";

        assert_eq!(value_type_of(checked, "a.ts:1"), TypeAnnotation::Omitted);
    }

    #[test]
    fn test_an_arrow_function_asserted_then_checked_by_satisfies_writes_its_value_type() {
        // 言い切った型は外側に `satisfies` が重なっても残る（型は `Builder`）
        let asserted = "const build = ((x) => x) as Builder satisfies unknown;\n";

        assert_eq!(value_type_of(asserted, "a.ts:1"), TypeAnnotation::Written);
    }

    #[test]
    fn test_an_arrow_function_assigned_to_a_bare_name_omits_its_value_type() {
        // 対照は上の 2 つ。外側の注釈を外しただけの違い
        let bare = "const build = (x: Amount) => x;\n";

        assert_eq!(value_type_of(bare, "a.ts:1"), TypeAnnotation::Omitted);
    }

    #[test]
    fn test_overload_declarations_carry_their_own_value_type_annotations() {
        // **注釈の有無は宣言ごとに違う。** 1 つにまとめると、書いた側の注釈で
        // 省いた側を測れたことにする
        let mixed = "export function read(a: string): string;\nexport function read(a: number);\nexport function read(a: unknown): unknown {\n  return a;\n}\n";
        let chunk = chunk_at(mixed, "a.ts:3").expect("切り出せる");

        let annotations: Vec<TypeAnnotation> = chunk
            .overload_declarations()
            .iter()
            .map(|declaration| match declaration.annotated_positions() {
                AnnotatedPositions::Declared { value_type, .. } => *value_type,
                AnnotatedPositions::AllWritten => TypeAnnotation::Written,
            })
            .collect();

        assert_eq!(
            annotations,
            vec![TypeAnnotation::Written, TypeAnnotation::Omitted]
        );
    }

    const OVERLOADED_FUNCTION: &str = r#"export function overloaded(a: string): string;
export function overloaded(a: number): number;
export function overloaded(a: unknown): unknown {
  return a;
}
"#;

    #[test]
    fn test_chunk_of_an_overloaded_function_points_at_every_declaration_name() {
        // 実装の位置を指した hover は 1 本目しか返さない。残りを尋ねるには
        // 宣言の名前の位置が要る
        let chunk = chunk_at(OVERLOADED_FUNCTION, "a.ts:3").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&chunk), vec![(1, 16), (2, 16)]);
    }

    #[test]
    fn test_chunk_of_a_function_without_overloads_has_no_declaration_names() {
        // 対照は上のテスト。同じ名前の宣言を外しただけの違い
        let plain = "export function overloaded(a: unknown): unknown {\n  return a;\n}\n";

        let chunk = chunk_at(plain, "a.ts:1").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&chunk), Vec::new());
    }

    #[test]
    fn test_chunk_of_an_overloaded_method_points_at_every_declaration_name() {
        // クラスのメソッドは `method_signature` で宣言される。関数と種別が違うので、
        // 片方だけ拾えていないかを見る
        let overloaded_method = r#"export class Calc {
  scale(a: string): string;
  scale(a: number): number;
  scale(a: unknown): unknown {
    return a;
  }
}
"#;

        let chunk = chunk_at(overloaded_method, "a.ts:4").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&chunk), vec![(2, 2), (3, 2)]);
    }

    /// 静的な側だけがオーバーロードされ、同じ名前のインスタンスメソッドが並ぶクラス。
    const OVERLOADED_ON_ONE_SIDE: &str = r#"export class Calc {
  static scale(a: string): string;
  static scale(a: unknown): unknown {
    return a;
  }
  scale(a: number): number {
    return a;
  }
}
"#;

    #[test]
    fn test_chunk_of_an_instance_method_leaves_out_a_static_declaration_of_the_same_name() {
        // クラスは同じ名前の静的メンバーとインスタンスメンバーを持てる。名前だけで
        // 結び付けると、**本数も 1 対 1 で揃う**ので突き合わせでは落ちず、
        // インスタンスメソッドの集合が静的な側の型で組み上がる
        let instance = chunk_at(OVERLOADED_ON_ONE_SIDE, "a.ts:6").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&instance), Vec::new());
    }

    #[test]
    fn test_chunk_of_a_static_method_keeps_its_own_declaration() {
        // 対照は上のテスト。同じ入力の静的な側を見る。静的かどうかで一律に落とすと、
        // こちらの宣言まで消える
        let statics = chunk_at(OVERLOADED_ON_ONE_SIDE, "a.ts:3").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&statics), vec![(2, 9)]);
    }

    #[test]
    fn test_chunk_of_an_overloaded_function_leaves_out_a_declaration_of_another_name() {
        // 同じスコープに別の名前の宣言が並ぶ形。名前で絞らないと集合に混ざり、
        // 本数がサーバの数えた本数と食い違う
        let two_overloaded = r#"export function overloaded(a: string): string;
export function other(a: string): string;
export function other(a: number): number;
export function overloaded(a: unknown): unknown {
  return a;
}
"#;

        let chunk = chunk_at(two_overloaded, "a.ts:4").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&chunk), vec![(1, 16)]);
    }

    #[test]
    fn test_chunk_of_an_overloaded_function_keeps_declarations_separated_by_a_comment() {
        // 対照は最初のテスト。宣言の間にコメントを挟んだだけの違い。隣接で切ると
        // コメントの有無で集合が変わる
        let commented = r#"export function overloaded(a: string): string;
// 文字列と数値を受ける
export function overloaded(a: number): number;
export function overloaded(a: unknown): unknown {
  return a;
}
"#;

        let chunk = chunk_at(commented, "a.ts:4").expect("切り出せる");

        assert_eq!(overload_positions_of_chunk(&chunk), vec![(1, 16), (3, 16)]);
    }

    /// そのチャンクのシグネチャに書かれた型名の綴り。
    fn type_names_of(chunk: &Chunk) -> Vec<&str> {
        chunk
            .type_references()
            .iter()
            .map(TypeReference::name)
            .collect()
    }

    #[test]
    fn test_chunk_type_references_cover_the_parameters_and_the_return_type() {
        let annotated =
            "export function scale(amount: Amount, rate: Rate): Total {\n  return amount;\n}\n";

        let chunk = chunk_at(annotated, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Amount", "Rate", "Total"]);
    }

    #[test]
    fn test_chunk_type_references_of_a_rust_function_cover_its_parameters_bounds_and_return_type() {
        // Rust のチャンクも尋ねる位置を持つ。空のままだと、比較に残る型名・トレイト名が
        // すべて「尋ねていない」に倒れる
        let source =
            "fn scale<T: Display>(amount: billing::Amount, item: T) -> Total {\n    todo!()\n}\n";
        let location: Location = "a.rs:1".parse().expect("テストが渡す位置は解釈できる");
        let tree = SyntaxTree::from_source(source, Grammar::Rust).expect("木にできる");

        let chunk = Chunk::find_enclosing(&location, &tree).expect("切り出せる");

        // 尋ねる順は答えに効かないので、並びは見ない
        let mut names = type_names_of(&chunk);
        names.sort_unstable();
        assert_eq!(names, vec!["Display", "Total", "billing::Amount"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_the_keyword_types() {
        // 対照として名前の付いた型を 1 つ置く。キーワードの型まで集めると、
        // 尋ねる相手が居ない名前へ問い合わせを送ることになる
        let mixed =
            "export function scale(amount: number, rate: Rate): string {\n  return \"\";\n}\n";

        let chunk = chunk_at(mixed, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Rate"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_the_type_variables_it_declares() {
        // 型変数を解決するとファイルごとに違う結果になり、総称型どうしが
        // 単一化できなくなる。対照として制約に書かれた型名を 1 つ置く
        let generic =
            "export function pick<T extends Amount>(items: T[]): T {\n  return items[0];\n}\n";

        let chunk = chunk_at(generic, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Amount"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_a_type_variable_declared_inside_the_signature() {
        // 内側の `<T>` が外側の綴りを覆う形。外側だけを解決すると、差し込みが
        // 内側の宣言まで書き換えて `<number>(x: number) => number` になる。
        // 対照として、覆われていない型名を 1 つ置く
        let shadowed =
            "export function run(a: T, rate: Rate, cb: <T>(x: T) => T): void {\n  cb(a);\n}\n";

        let chunk = chunk_at(shadowed, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Rate"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_a_name_bound_by_a_mapped_type() {
        // `[K in "a"]` の `K` はこのシグネチャの中でだけ意味を持つ。外側の同じ綴りを
        // 解決すると、差し込みが `{ [string in "a"]: string }` を作る。
        // 対照として、束縛されていない型名を 1 つ置く
        let mapped = "export function pick(x: K, m: { [K in \"a\"]: K }, rate: Rate): void {\n  return;\n}\n";

        let chunk = chunk_at(mapped, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Rate"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_a_name_captured_by_infer() {
        // `infer U` の `U` はこのシグネチャの中でだけ意味を持つ。尋ねると宣言の場所が
        // その束縛になり、**同じ形の 2 つが別のファイルにあるだけで単一化できなくなる**。
        // 対照として、束縛されていない型名を 1 つ置く
        let inferred = "export function unwrap<T>(x: T extends Promise<infer U> ? U : never, rate: Rate): void {\n  return;\n}\n";

        let chunk = chunk_at(inferred, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Promise", "Rate"]);
    }

    #[test]
    fn test_chunk_type_references_keep_the_constraint_of_a_mapped_type() {
        // 対照は上のテスト。`[K in Keys]` の `Keys` は制約であって束縛ではない
        let constrained =
            "export function pick(m: { [K in Keys]: number }): void {\n  return;\n}\n";

        let chunk = chunk_at(constrained, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Keys"]);
    }

    #[test]
    fn test_chunk_type_references_cover_the_overload_declarations() {
        // 宣言にだけ現れる型名を解決しないと、開かれないエイリアスが比較に残る綴りへ出る。
        // 対照として、実装にだけ現れる型名を 1 つ置く
        let overloaded = r#"export function scale(a: Amount): Amount;
export function scale(a: Rate): Rate;
export function scale(a: Unknown): Unknown {
  return a;
}
"#;

        let chunk = chunk_at(overloaded, "a.ts:3").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Unknown", "Amount", "Rate"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_a_type_variable_bound_by_one_overload_declaration() {
        // 型変数の束縛は宣言ごとに閉じる。1 つの集合にまとめると、別の宣言の `T` が
        // 外側の `T` を隠す。対照として、束縛されていない型名を 1 つ置く
        let bound_by_one = r#"export function scale<T>(a: T): T;
export function scale(a: T, rate: Rate): T;
export function scale(a: unknown, rate?: unknown): unknown {
  return a;
}
"#;

        let chunk = chunk_at(bound_by_one, "a.ts:3").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["T", "Rate"]);
    }

    #[test]
    fn test_chunk_type_references_name_the_same_type_only_once() {
        // 尋ねる先は綴りごとに 1 箇所でよい。畳まないと同じ名前へ 2 度送る
        let repeated =
            "export function scale(amount: Amount, other: Amount): Amount {\n  return amount;\n}\n";

        let chunk = chunk_at(repeated, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Amount"]);
    }

    #[test]
    fn test_chunk_type_references_of_an_anonymous_chunk_cover_the_annotation_it_is_assigned_to() {
        // 無名のチャンクでは hover が代入先の名前を指すので、返る綴りは
        // `const aliased: Handler`。注釈を集めないと、この形は解決できない
        let assigned = "export const aliased: Handler = (value) => value.length;\n";

        let chunk = chunk_at(assigned, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Handler"]);
    }

    #[test]
    fn test_chunk_type_references_through_a_wrapper_cover_the_annotation_it_is_assigned_to() {
        // 包みの先に注釈がある形。包みで止めると `Handler` を集め損ね、
        // 開かれない綴りが比較に残る
        let wrapped_then_annotated =
            "export const aliased: Handler = ((value) => value.length)!;\n";

        let chunk = chunk_at(wrapped_then_annotated, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Handler"]);
    }

    #[test]
    fn test_chunk_type_references_cover_the_type_written_in_an_as_expression() {
        // 言い切った型は代入先ではなく包みに書かれている。hover が返すのはこちらの型
        let asserted =
            "export const asserted = ((value: any): any => value) as (v: Input) => Output;\n";

        let chunk = chunk_at(asserted, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Input", "Output"]);
    }

    #[test]
    fn test_chunk_type_references_cover_the_type_written_in_a_satisfies_expression() {
        let checked =
            "export const checked = ((value: any): any => value) satisfies (v: Input) => Output;\n";

        let chunk = chunk_at(checked, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Input", "Output"]);
    }

    #[test]
    fn test_chunk_type_references_cover_the_type_written_in_an_angle_bracket_assertion() {
        let angled = "export const angled = <(v: Input) => Output>((value: any): any => value);\n";

        let chunk = chunk_at(angled, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Input", "Output"]);
    }

    #[test]
    fn test_chunk_type_references_cover_the_type_arguments_it_was_instantiated_with() {
        // 型変数は宣言したこのシグネチャの中でだけ意味を持つので数えない。
        // 渡した側（`Input`）は別のファイルで宣言されうるので数える
        let instantiated = "export const made = (<T>(value: T): T => value)<Input>;\n";

        let chunk = chunk_at(instantiated, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Input"]);
    }

    #[test]
    fn test_chunk_type_references_keep_a_wrapper_type_spelled_like_a_type_variable_of_the_chunk() {
        // 包みに書かれた `Shape` は外側の宣言を指す。チャンクが宣言した型変数の綴りと
        // 重なっても、**包みはその型変数の届く範囲の外**なので落とせない
        let colliding_spellings =
            "export const made = (<Shape>(value: Shape): Shape => value)<Shape>;\n";

        let chunk = chunk_at(colliding_spellings, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Shape"]);
    }

    #[test]
    fn test_chunk_type_references_keep_a_type_of_the_chunk_spelled_like_a_type_variable_of_the_wrapper()
     {
        // 逆向き。チャンクに書かれた `Shape` は外側の宣言を指し、包みが宣言した
        // 型変数はそこまで届かない
        let colliding_spellings = "export const asserted = ((value: Shape): Shape => value) as <Shape>(v: Shape) => Shape;\n";

        let chunk = chunk_at(colliding_spellings, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Shape"]);
    }

    #[test]
    fn test_chunk_type_references_keep_an_annotation_spelled_like_a_type_variable_of_the_wrapper() {
        // 包みが言い切った型と代入先の注釈は互いに独立した範囲。包みの型変数は
        // 代入先まで届かないので、綴りが重なっても代入先の `Handler` は落とせない
        let colliding_outer_spellings =
            "export const f: Handler = ((x: any) => x) as <Handler>(x: Handler) => Handler;\n";

        let chunk = chunk_at(colliding_outer_spellings, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Handler"]);
    }

    #[test]
    fn test_chunk_type_references_leave_out_a_type_variable_the_wrapper_declares() {
        // 対照は上の 2 件。綴りが重なっていなければ、包みが宣言した型変数は
        // その綴りの中でだけ意味を持つので数えない
        let declared_in_the_wrapper =
            "export const asserted = ((value: Text): Text => value) as <T>(v: T) => T;\n";

        let chunk = chunk_at(declared_in_the_wrapper, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Text"]);
    }

    #[test]
    fn test_chunk_type_references_of_a_named_chunk_leave_out_the_type_written_in_the_wrapper() {
        // 対照は上の 4 件。自分の名前を持つので hover は関数自身の型を返し、
        // 包みに書かれた型は綴りに現れない
        let named_then_asserted = "const named = (function inner(value: Text): Text {\n\
                                   \x20 return value;\n\
                                   }) as (v: Other) => Other;\n";

        let chunk = chunk_at(named_then_asserted, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Text"]);
    }

    #[test]
    fn test_chunk_type_references_of_a_named_chunk_leave_out_the_annotation_it_is_assigned_to() {
        // 対照は上のテスト。自分の名前を持つので hover は関数自身の型を返し、
        // 注釈を書いてあるこの形では `Formatter` が綴りに現れない。注釈を省いた位置には
        // 代入先から推論された型名が出るが、それでも集めない理由は
        // `type_reference::outer_annotated_nodes_of` の Why not
        let named =
            "const named: Formatter = function inner(value: Text): Text {\n  return value;\n};\n";

        let chunk = chunk_at(named, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Text"]);
    }

    #[test]
    fn test_chunk_type_references_of_a_named_chunk_leave_out_a_type_only_the_assignment_writes() {
        // 対照は同じ綴りの中の `Output`（このチャンク自身が書いた戻り値の注釈）。
        // `Input` は代入先の注釈にしか無く、hover の綴りには**注釈を省いた引数の位置**に
        // だけ現れる。その位置の出現は綴りで引かないので、集めても答えは動かない
        // （`type_reference::outer_annotated_nodes_of` の Why not。Issue #202）
        let inferred_parameter = "const named: (x: Input) => Output = function inner(x): Output {\n\
                                  \x20 return build(x);\n\
                                  };\n";

        let chunk = chunk_at(inferred_parameter, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Output"]);
    }

    #[test]
    fn test_chunk_type_references_cover_the_arguments_of_a_generic_type() {
        // 総称型は名前と型引数が同じ部分木にいる。名前で止めると型引数を数え落とす
        let nested = "export function unwrap(box: Box<User>): User {\n  return box.value;\n}\n";

        let chunk = chunk_at(nested, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Box", "User"]);
    }

    #[test]
    fn test_chunk_type_reference_points_at_the_name_in_the_source() {
        // 位置がずれると、サーバは別の識別子について答える
        let annotated = "export function scale(amount: Amount): number {\n  return amount;\n}\n";

        let chunk = chunk_at(annotated, "a.ts:1").expect("切り出せる");

        let reference = chunk
            .type_references()
            .first()
            .expect("型名が 1 つ書かれている");
        assert_eq!(reference.position().line(), line(1));
        assert_eq!(reference.position().character(), 30);
    }

    #[test]
    fn test_chunk_type_references_hold_a_qualified_type_name_as_one_spelling() {
        // 末尾の `Amount` だけを集めると、差し込みが `money.number` を作る。
        // 対照として修飾されていない型名を 1 つ置く
        let qualified =
            "export function scale(amount: money.Amount, rate: Rate): number {\n  return 0;\n}\n";

        let chunk = chunk_at(qualified, "a.ts:1").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["money.Amount", "Rate"]);
    }

    #[test]
    fn test_a_qualified_type_name_is_asked_about_at_its_leaf() {
        // 先頭の `money` は名前空間で、そこへ尋ねても型の宣言は返らない
        let qualified = "export function scale(amount: money.Amount): number {\n  return 0;\n}\n";

        let chunk = chunk_at(qualified, "a.ts:1").expect("切り出せる");
        let asked = chunk
            .type_references()
            .first()
            .expect("型名が 1 つある")
            .position();

        // `money.` の分だけ後ろを指す
        assert_eq!(asked.character(), 36);
    }

    #[test]
    fn test_chunk_type_references_of_a_constructor_hold_the_class_it_constructs() {
        // hover は `constructor Box(value: string): Box` を返す。戻り値の `Box` は
        // メソッドの中に書かれていないが、囲むクラスの宣言に書かれている
        let constructed =
            "export class Box {\n  constructor(value: string) {\n    void value;\n  }\n}\n";

        let chunk = chunk_at(constructed, "a.ts:2").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["Box"]);
    }

    #[test]
    fn test_chunk_type_references_of_a_constructor_hold_the_constraints_of_the_class() {
        // hover は `constructor Box<T extends Shape>(value: T): Box<T>` を返す。制約の
        // `Shape` もクラスの宣言に書かれているので、尋ねる位置はある
        //
        // `T` はコンストラクタ自身の引数の注釈から入る（束縛しているのはクラスの側で、
        // このノードのスコープでは自由な名前）。**比較に残る綴りでは束縛されている**ので、
        // 多く尋ねるだけで答えは変わらない（`syntax::type_structure`）
        let constrained = "export class Box<T extends Shape> {\n  constructor(value: T) {\n    void value;\n  }\n}\n";

        let chunk = chunk_at(constrained, "a.ts:2").expect("切り出せる");

        assert_eq!(type_names_of(&chunk), vec!["T", "Shape", "Box"]);
    }

    #[test]
    fn test_chunk_type_references_of_a_method_leave_out_the_class_it_belongs_to() {
        // 対照は上のテスト。**普通のメソッドの戻り値は囲むクラスではない**ので、
        // クラスの名前は hover の綴りに現れない
        let method = "export class Box {\n  sized(value: string): number {\n    return value.length;\n  }\n}\n";

        let chunk = chunk_at(method, "a.ts:2").expect("切り出せる");

        assert!(chunk.type_references().is_empty());
    }

    #[test]
    fn test_chunk_type_references_of_a_signature_written_with_keyword_types_only_are_empty() {
        let plain = "export function scale(amount: number): number {\n  return amount;\n}\n";

        let chunk = chunk_at(plain, "a.ts:1").expect("切り出せる");

        assert!(chunk.type_references().is_empty());
    }

    #[test]
    fn test_chunk_of_an_accessor_returning_a_field_is_undersized() {
        // 1〜3 行のアクセサは形が 1 つしかなく、どれとも構造類似度 1.0 で並ぶ（Issue #271）
        let accessor = r#"impl Signals {
    pub fn structural_similarity(&self) -> StructuralSimilarity {
        self.structural_similarity
    }
}
"#;
        let file_chunks = rust_chunks_of(accessor, TestFunctions::Excluded);
        let chunk = file_chunks
            .chunks()
            .iter()
            .find(|chunk| chunk.lines().start().to_index() == 1)
            .expect("2 行目のメソッドがチャンクになる");

        assert!(chunk.is_undersized());
    }

    #[test]
    fn test_chunk_of_a_three_line_function_that_does_its_own_work_is_not_undersized() {
        // 行数ではアクセサと同じ 3 行。下限をここまで上げると、構造の重複の真陽性が消える
        let tax_for = r#"export function taxFor(amount: number, rate: number = DEFAULT_RATE): number {
  return roundToCents(amount * rate);
}
"#;
        let file_chunks = chunks_at(tax_for, "src/billing/tax.ts");
        let [chunk] = file_chunks.chunks() else {
            panic!("関数 1 つがチャンクになる");
        };

        assert!(!chunk.is_undersized());
    }

    fn java_chunks_of(source: &str, test_functions: TestFunctions) -> FileChunks {
        let tree =
            SyntaxTree::from_source(source, Grammar::Java).expect("テストが渡すソースは木にできる");

        FileChunks::from_tree(&tree, Path::new("src/A.java"), test_functions)
    }

    /// チャンクの名前の綴り。名前の位置の行から、その列以降の識別子を読む。
    fn names_of(source: &str, file_chunks: &FileChunks) -> Vec<String> {
        file_chunks
            .chunks()
            .iter()
            .map(|chunk| {
                let position = chunk.name_position().expect("Java のチャンクは名前を持つ");
                let line = source
                    .lines()
                    .nth(position.line().to_index())
                    .expect("名前の行はソースにある");
                line.chars()
                    .skip(position.character())
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            })
            .collect()
    }

    #[test]
    fn test_java_method_constructor_and_compact_constructor_become_three_chunks() {
        let source = r#"class Account {
    Account(int balance) {
        this.balance = balance;
    }

    int deposit(int amount) {
        return balance + amount;
    }
}

record Range(int low, int high) {
    Range {
        check(low, high);
    }
}
"#;
        let file_chunks = java_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(
            names_of(source, &file_chunks),
            vec!["Account", "deposit", "Range"]
        );
    }

    #[test]
    fn test_java_abstract_interface_method_and_lambda_do_not_become_chunks() {
        // 対照として本体のあるメソッドを 1 つ置く。チャンクになるのはそれだけ
        let source = r#"interface Shape {
    double area();
}

class Square {
    Runnable printer() {
        return () -> System.out.println("square");
    }
}
"#;
        let file_chunks = java_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(names_of(source, &file_chunks), vec!["printer"]);
    }

    const TEST_CLASS: &str = r#"class AccountTest {
    @BeforeEach
    void setUp() {
        account = new Account(0);
    }

    @Test
    void depositAddsTheAmount() {
        assertEquals(1, account.deposit(1));
    }

    @ParameterizedTest
    @ValueSource(ints = {1, 2})
    void depositsArePositive(int amount) {
        assertTrue(account.deposit(amount) > 0);
    }

    @org.junit.Test
    public void qualifiedTest() {
        assertEquals(0, account.balance());
    }

    @Test(timeout = 1)
    void timedTest() {
        account.deposit(1);
    }

    @TestFactory
    Stream<DynamicTest> generatedTests() {
        return Stream.empty();
    }
}
"#;

    #[test]
    fn test_java_excluding_test_functions_leaves_out_methods_annotated_as_tests() {
        let file_chunks = java_chunks_of(TEST_CLASS, TestFunctions::Excluded);

        assert_eq!(
            names_of(TEST_CLASS, &file_chunks),
            vec!["setUp", "generatedTests"],
            "注釈の名前の末尾が Test のメソッドだけが外れる（`@BeforeEach` / `@TestFactory` は残る）"
        );
        assert_eq!(file_chunks.excluded_test_function_count(), 4);
    }

    #[test]
    fn test_java_including_test_functions_keeps_methods_annotated_as_tests() {
        let file_chunks = java_chunks_of(TEST_CLASS, TestFunctions::Included);

        assert_eq!(
            names_of(TEST_CLASS, &file_chunks),
            vec![
                "setUp",
                "depositAddsTheAmount",
                "depositsArePositive",
                "qualifiedTest",
                "timedTest",
                "generatedTests"
            ]
        );
        assert_eq!(file_chunks.excluded_test_function_count(), 0);
    }

    #[test]
    fn test_java_annotation_after_type_parameters_does_not_mark_a_test_function() {
        // `modifiers` の外に並ぶ注釈は見ない。対照の `@Test` は `modifiers` の中
        let source = r#"class Generic {
    public <T> @Test void afterTypeParameters(T value) {
        consume(value);
    }

    @Test
    public <T> void inModifiers(T value) {
        consume(value);
    }
}
"#;
        let file_chunks = java_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(names_of(source, &file_chunks), vec!["afterTypeParameters"]);
    }

    #[test]
    fn test_java_test_annotation_inside_a_method_marks_only_the_annotated_declaration() {
        // 外側のメソッドの引数の注釈と、本体の中の匿名クラスのメソッドの注釈は、
        // 外側のメソッドの印ではない。外れるのは注釈を直接付けた内側のメソッドだけ
        let source = r#"class Factory {
    Runnable build(@Test int seed) {
        return new Runnable() {
            @Test
            public void run() {
                consume(seed);
            }
        };
    }
}
"#;
        let file_chunks = java_chunks_of(source, TestFunctions::Excluded);

        assert_eq!(names_of(source, &file_chunks), vec!["build"]);
        assert_eq!(file_chunks.excluded_test_function_count(), 1);
    }

    #[test]
    fn test_java_chunk_spells_every_annotatable_position_in_source() {
        // 引数・戻り値の型は必ず書かれる（`var` はローカル変数だけ）
        let source = r#"class Account {
    int deposit(int amount) {
        return balance + amount;
    }
}
"#;
        let file_chunks = java_chunks_of(source, TestFunctions::Excluded);
        let [chunk] = file_chunks.chunks() else {
            panic!("メソッド 1 つがチャンクになる");
        };

        assert_eq!(chunk.annotated_positions(), &AnnotatedPositions::AllWritten);
    }

    #[test]
    fn test_java_chunk_at_a_line_inside_a_method_covers_that_method() {
        let source = r#"class Account {
    int deposit(int amount) {
        return balance + amount;
    }
}
"#;
        let location: Location = "src/A.java:3".parse().expect("位置は解釈できる");
        let tree = SyntaxTree::from_source(source, Grammar::Java).expect("木にできる");

        let chunk = Chunk::find_enclosing(&location, &tree).expect("メソッドを切り出せる");

        assert_eq!(chunk.lines().start().get(), 2);
        assert_eq!(chunk.lines().end().get(), 4);
    }
}
