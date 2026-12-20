//! 判定の材料。
//!
//! 測れなかったことを 0.0 や「中立」で埋めず、**取れなかった理由をバリアントに出す**
//! (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
//! 埋めてしまうと、後段も読者も「そういう値だった」と「見ていない」を区別できない。

use std::num::NonZeroUsize;

use crate::domain_declaration::{AmbiguousDomain, DomainName};
use crate::semantics::callee_domain::CalleeDomains;
use crate::semantics::caller_domain::{CallerDomains, ReferenceSourceError};
use crate::semantics::resolved_type::UnopenedReason;
use crate::semantics::type_signature::UntracedReason;
use crate::similarity::Similarity;
use crate::syntax::import::ImportsUnavailable;
use crate::syntax::leaf_divergence::DivergentLeaves;
use crate::syntax::module_distance::ModuleDistance;

/// 1 つのペアについて測ったシグナル一式。
///
/// Stage 1（`syntax`）が採る 4 つと、Stage 2（`semantics`）が採る 3 つ
/// （`docs/dryguard-plan.md`「Stage 3: 分類」）。
#[derive(Debug, Clone, PartialEq)]
pub struct Signals {
    structural_similarity: StructuralSimilarity,
    leaf_divergence: LeafDivergence,
    import_overlap: ImportOverlap,
    module_separation: ModuleSeparation,
    type_signature_match: TypeSignatureMatch,
    caller_domain_overlap: CallerDomainOverlap,
    callee_domain_overlap: CalleeDomainOverlap,
}

impl Signals {
    /// Stage 1 で測った 4 つのシグナルをまとめる。
    ///
    /// `module_distance` はディレクトリの段数で、**宣言を見ない**。どちらかのファイルが
    /// `dryguard.toml` の宣言に当たったときは [`Self::with_declared_domains`] で重ねる。
    ///
    /// Stage 2 の 3 つは「LSP に尋ねていない」になる。**これは既定値ではなく、
    /// 尋ねていないという実際の状態**で、尋ねようとして届かなかった
    /// （[`SemanticsUnavailable::LspUnusable`] など）とは別物
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    pub fn new(
        structural_similarity: StructuralSimilarity,
        leaf_divergence: LeafDivergence,
        import_overlap: ImportOverlap,
        module_distance: ModuleDistance,
    ) -> Self {
        Self {
            structural_similarity,
            leaf_divergence,
            import_overlap,
            module_separation: ModuleSeparation::Directories(module_distance),
            type_signature_match: TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            caller_domain_overlap: CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callee_domain_overlap: CalleeDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
        }
    }

    /// Stage 2 で測ったシグナルを重ねる。
    ///
    /// 重ねる形にしているのは、**Stage 1 だけで判定できる状態を残す**ため
    /// (`rules/architecture.md`「依存方向のルール」)。
    pub fn with_semantics(
        self,
        type_signature_match: TypeSignatureMatch,
        caller_domain_overlap: CallerDomainOverlap,
    ) -> Self {
        Self {
            type_signature_match,
            caller_domain_overlap,
            ..self
        }
    }

    /// 2 つのファイルが当たった `dryguard.toml` の宣言を重ねる。ディレクトリの段数は見なくなる。
    ///
    /// **宣言が推定に勝つ**（`docs/dryguard-plan.md`「Stage 3: 分類」）。
    ///
    /// **[`Self::new`] と分けてある。** 宣言は Stage 1 のシグナルではなく設定から来るもので、
    /// 宣言を書かない利用者の組み立ては今までと同じ形で済む
    /// （[`Self::with_callee_domain_overlap`] を分けているのと同じ形）。
    pub fn with_declared_domains(self, declared_domains: DeclaredDomains) -> Self {
        Self {
            module_separation: ModuleSeparation::Declared(declared_domains),
            ..self
        }
    }

    /// 呼び出し先ドメインの重なりを重ねる。
    ///
    /// **[`Self::with_semantics`] と分けてある。** 呼び出し先は hover / references と
    /// 別の問い合わせ（callHierarchy）で、サーバによって答えが不安定なことがある
    /// （`docs/dryguard-plan.md`「リスクと対処」）。重ねなければ「尋ねていない」のまま残り、
    /// 残りの 6 つだけで判定できる。
    pub fn with_callee_domain_overlap(self, callee_domain_overlap: CalleeDomainOverlap) -> Self {
        Self {
            callee_domain_overlap,
            ..self
        }
    }

    /// 正規化トークン列の gram の重なりで測った構造の似かた。
    pub fn structural_similarity(&self) -> StructuralSimilarity {
        self.structural_similarity
    }

    /// 位置が揃う 2 つのチャンクの、同じ位置の葉の綴りの違い。
    pub fn leaf_divergence(&self) -> &LeafDivergence {
        &self.leaf_divergence
    }

    /// 2 つのチャンクが属するファイルの、依存先の重なり。
    pub fn import_overlap(&self) -> ImportOverlap {
        self.import_overlap
    }

    /// 2 つのファイルの隔たり。ディレクトリの段数か、宣言したドメイン。
    pub fn module_separation(&self) -> &ModuleSeparation {
        &self.module_separation
    }

    /// 2 つのチャンクの型シグネチャが単一化できるか。
    pub fn type_signature_match(&self) -> TypeSignatureMatch {
        self.type_signature_match
    }

    /// 2 つのチャンクの呼び出し元ドメインの重なり。
    pub fn caller_domain_overlap(&self) -> &CallerDomainOverlap {
        &self.caller_domain_overlap
    }

    /// 2 つのチャンクの呼び出し先ドメインの重なり。
    pub fn callee_domain_overlap(&self) -> &CalleeDomainOverlap {
        &self.callee_domain_overlap
    }
}

/// 構造類似度のシグナル。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StructuralSimilarity {
    /// 測れた類似度。
    Measured(Similarity),
    /// どちらかのチャンクからトークンが 1 つも取れず、測れなかった。
    NoTokens,
}

/// 位置が揃う 2 つのチャンクの、同じ位置の葉の綴りの違いのシグナル
/// （`rules/naming.md` の `leaf divergence`）。
///
/// **違いが無いことと、比べていないことを分ける。** 正規化トークン列が揃わないペアは
/// 位置の対応が無く、比べていない。「違いが無い」で埋めると、構造類似度 1.0 未満の
/// ペアまで付け替えただけの複製として読める
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafDivergence {
    /// 位置が揃い、違いは束縛した名前の一貫した付け替えだけ。
    NoDivergence,
    /// 位置が揃い、綴りの違う葉がある。
    Diverged(DivergentLeaves),
    /// 正規化トークン列が一致せず、比べなかった。
    UnalignedTokens,
    /// どちらかのチャンクからトークンが 1 つも取れず、比べなかった。
    NoTokens,
}

/// 依存モジュールの重なりのシグナル。
///
/// **片側に import が無いときを 0.00 にしない。** 重なりが 0.00 なのは依存先が
/// 食い違っている証拠だが、片側に import が無いのは材料が無いだけで、
/// 同じ値にすると判定も読者も両者を区別できない。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImportOverlap {
    /// 測れた重なり。
    Measured(Similarity),
    /// どちらかのファイルで依存先の集合を作れず、測れなかった。
    ///
    /// **理由を落とさない。** 宣言が無いのと、書いてあるのに読み取れなかったのとで
    /// **利用者が次にすることが違う** (`rules/architecture.md`「理由は落とさない」)。
    Unavailable(ImportsUnavailable),
}

/// 2 つのファイルの隔たりのシグナル（`module separation`）。
///
/// **どちらかのファイルが宣言に当たれば、段数を見ない。** 段数はドメイン境界の代理指標で、
/// 宣言は利用者が明示した境界（`docs/dryguard-plan.md`「Stage 3: 分類」の「宣言が推定に勝つ」）。
///
/// **Why not（段数を宣言で書き換える）**: 宣言した 2 つのドメインの間に「何段」は無い。
/// 同じ宣言なら 0 段と読ませるような値を作ると、`--explain` が測っていない段数を出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleSeparation {
    /// どちらのファイルも宣言に当たらず、ディレクトリの段数で測った。
    Directories(ModuleDistance),
    /// 少なくとも片方のファイルが宣言に当たり、宣言したドメインで比べた。
    Declared(DeclaredDomains),
}

/// 2 つのファイルが当たった宣言。**少なくとも片方は当たっている。**
///
/// 両方とも当たっていない形を作らせないのは、それが [`ModuleSeparation::Directories`] の
/// 役目だから（`rules/coding.md`「不正な状態を型で表現できなくする」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredDomains {
    domain_a: Option<DomainName>,
    domain_b: Option<DomainName>,
}

impl DeclaredDomains {
    /// 両側が当たった宣言から作る。当たらなかった側は `None`。
    ///
    /// どちらも当たっていなければ作れないので `None` を返す。
    pub fn new(domain_a: Option<DomainName>, domain_b: Option<DomainName>) -> Option<Self> {
        if domain_a.is_none() && domain_b.is_none() {
            return None;
        }
        Some(Self { domain_a, domain_b })
    }

    /// 先に指定されたほうのファイルが当たった宣言。
    pub fn domain_a(&self) -> Option<&DomainName> {
        self.domain_a.as_ref()
    }

    /// 後に指定されたほうのファイルが当たった宣言。
    pub fn domain_b(&self) -> Option<&DomainName> {
        self.domain_b.as_ref()
    }

    /// 2 つのファイルが同じ宣言に当たったか。
    ///
    /// **片方だけが当たったときは同じにしない。** 宣言に当たらなかったファイルは、
    /// 宣言を書いた人がそのドメインに含めなかったファイル（`semantics::domain::Domain`）。
    pub fn is_same_domain(&self) -> bool {
        match (&self.domain_a, &self.domain_b) {
            (Some(domain_a), Some(domain_b)) => domain_a == domain_b,
            (Some(_), None) | (None, Some(_)) | (None, None) => false,
        }
    }
}

/// Stage 2 へ届かなかった理由。
///
/// **どの Stage 2 シグナルも同じ理由で欠ける。** サーバに尋ねる前に止まるので、
/// 1 つだけが取れることはない。1 つの型を全部が持つことで、理由を足したときに
/// 同じバリアントを何箇所へも書き足さずに済む。
///
/// **1 つにまとめない。** サーバを使えないのと、根を決められないのと、
/// 候補ペアでないから尋ねていないのとで**利用者が次にすることが違う**
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
/// `pipeline::SemanticsError` のバリアントと 1 対 1 で対応する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticsUnavailable {
    /// LSP に尋ねていない（Stage 1 のシグナルだけで組み立てた）。
    NotAsked,
    /// 構造が似ておらず候補ペアではないので尋ねなかった。
    ///
    /// 似ていないペアの判定は Stage 2 で変わらないので、**サーバを起こす前に降りる**
    /// (`docs/dryguard-plan.md`「候補ペアに対してだけ問い合わせる」)。
    NotACandidate,
    /// サーバに開かせる形にできなかった。
    DocumentUnopenable,
    /// ワークスペースの根を決められなかった。
    WorkspaceRootUndecidable,
    /// LSP サーバを使えなかった（起動できない / 握手できない / 会話が途切れた）。
    LspUnusable,
}

/// 型シグネチャが単一化できるかのシグナル（Stage 2）。
///
/// **取れなかった理由を 1 つにまとめない。** どれなのかで**利用者が次に試すことが違う**
/// （サーバを入れる / サーバを替える / そのチャンクを諦める / dryguard 側の穴）。
/// `lsp::HoverOutcome` が理由を分けて持っているのを、そのままここまで運ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeSignatureMatch {
    /// 2 つの型シグネチャが同じ型構造に重なる。
    Unifiable,
    /// 重ならない。
    NotUnifiable,
    /// サーバの答えまで届かなかった。
    Unavailable {
        /// 届かなかった理由。
        reason: SemanticsUnavailable,
    },
    /// どちらかのチャンクが名前を持たず、尋ねる位置を決められなかった。
    NoName,
    /// サーバがその位置に型を持たなかった。
    NoTypeThere,
    /// hover の応答を `lsp` が読めなかった。
    UnreadableHover,
    /// 尋ねるたびにサーバが作業を始めるので、hover の答えが落ち着かなかった。
    ///
    /// **途中の綴りを比較に使わない。** 読み込み前の hover は推論された型に `any` を綴り、
    /// `any` どうしは重なるので、**中身の違う 2 つが `Unifiable` に出る**（偽陽性）
    /// （`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」）。
    ServerStillWorking,
    /// 綴りは返ったが、`semantics` が型シグネチャへ直せなかった。
    UnreadableSignature,
    /// サーバが数えたオーバーロードの本数と、揃えられた本数が食い違う。
    ///
    /// hover はオーバーロードされた関数について 1 本しか綴らない。揃っていない集合を
    /// 比べると、**隠れているオーバーロードが違う 2 つを単一化可能と答える**
    /// （`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」）。
    OverloadSetMiscounted {
        /// サーバが数えた本数。**0 にはならない**（`semantics::type_signature`）。
        counted: NonZeroUsize,
        /// こちらが揃えられた本数。
        found: usize,
    },
    /// サーバが hover を提供していない。
    HoverNotProvided,
    /// そのチャンクの hover の綴りを読む側が、dryguard にまだ無い（Java の、名前で言える型に
    /// 囲まれていないメンバー）。
    ///
    /// **`UnreadableSignature` と混ぜない。** あちらはサーバの綴りの側、こちらは
    /// dryguard の側の話で、利用者が次にすることが違う。
    NoSignatureReader,
    /// **比較に残る綴りに現れる**型名を開けなかった。
    ///
    /// 開けなかった型名が比較に残る綴りに現れなければ、判定は変わらないので
    /// ここには来ない（`rules/architecture.md`
    /// 「取れなかったシグナルを既定値で埋めない」の「どこまでを取れなかったに数えるか」）。
    UnopenedTypeName {
        /// 開けなかった理由。
        reason: UnopenedReason,
    },
    /// **比較に残る綴りに現れる**型名を、そもそも尋ねていない。
    ///
    /// `typeDefinition` を向ける位置を作れなかった型名は綴りのまま残る。綴りのまま
    /// 比べると、**別々のファイルが同じ綴りで宣言した構造の違う型が単一化可能に出る**
    /// （偽陽性）。
    ///
    /// **`UnopenedTypeName` と混ぜない。** あちらは尋ねた結果辿れなかったもので、
    /// 利用者が次にすることが違う（あちらはサーバやファイルの側、こちらは
    /// **対象のコードか dryguard の側**）(`rules/naming.md`「`untraced type name` と
    /// `unopened` を混ぜない」)。
    UntracedTypeName {
        /// 尋ねていない理由。
        reason: UntracedReason,
    },
    /// **比較に残る綴りに、指す先が書かれた場所で決まる綴りが現れた。**
    ///
    /// `typeof localValue` / `{ [key]: string }` / `import("./local").T` / `this` は
    /// 型名のノードにならないので辿る位置を作れない。綴りのまま比べると、**別々の
    /// ファイルの構造の違う値が単一化可能に出る**（偽陽性）。
    ///
    /// **`UntracedTypeName` と混ぜない。** あちらは**型名ではある**ので注釈を書けば
    /// 尋ねる位置ができうるが（集め損ねていただけのこともある）、こちらは
    /// **型名にするところから要る**（`rules/naming.md`
    /// 「`site-dependent spelling` を `untraced type name` と混ぜない」）。
    SiteDependentSpelling,
}

/// 呼び出し元ドメインの重なりのシグナル（Stage 2）。
///
/// **どこに置かれているか（`module distance`）とは別のシグナル。** こちらは
/// 実際に誰が使っているかで、置き場所の代理指標を置き換えるのではなく重ねる
/// (`rules/naming.md`「`module distance` と `caller domain` を混ぜない」)。
#[derive(Debug, Clone, PartialEq)]
pub enum CallerDomainOverlap {
    /// 両側の呼び出し元が取れた。
    Measured(MeasuredCallerDomains),
    /// サーバの答えまで届かなかった。
    Unavailable {
        /// 届かなかった理由。
        reason: SemanticsUnavailable,
    },
    /// どちらかのチャンクが名前を持たず、尋ねる位置を決められなかった。
    NoName,
    /// プロジェクトの印を持たないファイルがあり、参照元が揃うか確かめられない。
    ///
    /// **印の下に無いファイルでは、根をどれだけ広げても参照元は揃わない。** サーバは
    /// 開かせたファイルとその import 先だけでプロジェクトを組み立て、呼び出し元はその
    /// 向きの逆にあるため（`lsp::ServerCommand::project_markers`）。
    ///
    /// **`NoReferences` と分ける。** どちらも呼び出し元が返らないが、こちらは
    /// **確かめられていない**、あちらは**1 件も無いというサーバの答え**
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    ProjectUnrooted {
        /// 探した印の名前。利用者が何を置けばよいかを出すのに要る。
        ///
        /// **綴りを出力側に書き写さない。** サーバごとに決まる情報なので、
        /// 書き写すとサーバを足したときに食い違う（`lsp::ServerCommand::project_markers`）。
        markers: Vec<String>,
    },
    /// 印はあるが、サーバはそのファイルをその印のプロジェクトの一員として扱っていない。
    ///
    /// 印のファイルは `files` / `include` / `exclude` で範囲を絞れる。範囲から外れた
    /// ファイルには、**祖先に印があっても**サーバがその場で組み立てたプロジェクトが
    /// 割り当たり、参照元は開かせていない呼び出し元を取りこぼす。
    ///
    /// **`ProjectUnrooted` と分ける。** どちらも参照元が揃わないが、
    /// **利用者が直す先が違う**（印を置く / 印の範囲を直す）
    /// (`rules/architecture.md`「理由は落とさない」)。
    OutsideProject {
        /// 探した印の名前。範囲を直す相手がどのファイルかを出すのに要る。
        markers: Vec<String>,
    },
    /// 印はあるが、サーバに所属を尋ねる手立てが無く、参照元が揃うか確かめられない。
    ///
    /// **印の下にあることは一員であることを意味しない。** 印のファイルは範囲を絞れるので、
    /// 尋ねられないサーバでは範囲内かどうかを言えない。
    ///
    /// **`OutsideProject` と分ける。** あちらは**範囲外だと確かめた**答えで、こちらは
    /// **確かめる術が無い**。利用者が直す先も違う（印の範囲 / 使うサーバ）。
    ProjectMembershipNotProvided,
    /// どちらかのチャンクに数える参照元がない（Rust・Swift・Java のテスト内の参照は除く）。
    NoReferences,
    /// 参照元は返ったが、パスとして読めない URI が混じっていた。
    UnreadableReferences,
    /// Rust・Swift の参照元がテストの中にあるかを確かめられない。
    UnclassifiedReference(ReferenceSourceError),
    /// サーバが作業中で、落ち着いた答えを受け取れなかった。
    ServerStillWorking,
    /// サーバが references を提供していない。
    ReferencesNotProvided,
    /// 参照元のファイルが、`dryguard.toml` の名前の違う 2 つの宣言に当たった。
    ///
    /// **利用者が直す先は宣言の側**（glob を狭める）。サーバや対象のコードの話ではないので、
    /// 他の「測れない」と分ける。
    AmbiguousDomain(AmbiguousDomain),
}

/// 両側の呼び出し元と、そこから出る重なり。
///
/// **重なりを別の値として持たない。** 持つと、呼び出し元と食い違う重なりを
/// 組み立てられてしまう（`rules/coding.md`「不正な状態を型で表現できなくする」）。
///
/// 件数まで持つのは、根拠の文が分布（`billing 3件 / inventory 5件`）を出すため
/// (`docs/dryguard-plan.md`「出力イメージ」)。重なりの値だけでは、
/// どちらに寄っているかを言えない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasuredCallerDomains {
    callers_a: CallerDomains,
    callers_b: CallerDomains,
}

impl MeasuredCallerDomains {
    /// 両側の呼び出し元からまとめる。
    pub fn new(callers_a: CallerDomains, callers_b: CallerDomains) -> Self {
        Self {
            callers_a,
            callers_b,
        }
    }

    /// 呼び出し元ドメイン集合の Jaccard 係数。
    pub fn overlap(&self) -> Similarity {
        self.callers_a.jaccard(&self.callers_b)
    }

    /// 先に列挙したほうのチャンクの呼び出し元。
    pub fn callers_a(&self) -> &CallerDomains {
        &self.callers_a
    }

    /// 後に列挙したほうのチャンクの呼び出し元。
    pub fn callers_b(&self) -> &CallerDomains {
        &self.callers_b
    }
}

/// 呼び出し先ドメインの重なりのシグナル（Stage 2）。
///
/// **呼び出し元ドメインの重なりと同じ型にしない。** 向きが逆で（何に依存しているか /
/// 誰が使っているか）、取れなかった理由も問い合わせごとに違う
/// （`rules/naming.md`「`callee` と `reference` を混ぜない」）。
///
/// **依存先の重なり（[`ImportOverlap`]）とも別のシグナル。** あちらはファイル単位の宣言、
/// こちらは**そのチャンクが実際に呼んでいるもの**（`rules/naming.md`
/// 「`callee` を `import` と混ぜない」）。
#[derive(Debug, Clone, PartialEq)]
pub enum CalleeDomainOverlap {
    /// 両側の呼び出し先が取れた。
    Measured(MeasuredCalleeDomains),
    /// サーバの答えまで届かなかった。
    Unavailable {
        /// 届かなかった理由。
        reason: SemanticsUnavailable,
    },
    /// どちらかのチャンクが名前を持たず、尋ねる位置を決められなかった。
    NoName,
    /// どちらかのチャンクで、その位置に呼び出し関係の起点が無かった。
    NoCallHierarchyItem,
    /// どちらかのチャンクで起点が 2 つ以上返り、どれがそのチャンクのものか決められなかった。
    SeveralCallHierarchyItems {
        /// 返った起点の数。どれだけ曖昧だったかを出すのに要る。
        count: usize,
    },
    /// どちらかのチャンクに呼び出し先が 1 件も返らなかった。
    NoCallees,
    /// どちらかのチャンクの呼び出し先が、どれも依存パッケージの中だった。
    ///
    /// **0.00 にしない。** 言語の lib しか呼ばない関数はどこにでもあり、それは
    /// 依存先が食い違っている証拠でも、共有している証拠でもない
    /// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
    OnlyExternalCallees,
    /// 呼び出し先は返ったが、パスとして読めない URI が混じっていた。
    UnreadableCallees,
    /// サーバが作業中で、落ち着いた答えを受け取れなかった。
    ServerStillWorking,
    /// サーバが callHierarchy を提供していない。
    CallHierarchyNotProvided,
    /// 呼び出し先のファイルが、`dryguard.toml` の名前の違う 2 つの宣言に当たった。
    ///
    /// 分ける理由は [`CallerDomainOverlap::AmbiguousDomain`] と同じ。
    AmbiguousDomain(AmbiguousDomain),
}

/// 両側の呼び出し先と、そこから出る重なり。
///
/// **重なりを別の値として持たない**のは [`MeasuredCallerDomains`] と同じ理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasuredCalleeDomains {
    callees_a: CalleeDomains,
    callees_b: CalleeDomains,
}

impl MeasuredCalleeDomains {
    /// 両側の呼び出し先からまとめる。
    pub fn new(callees_a: CalleeDomains, callees_b: CalleeDomains) -> Self {
        Self {
            callees_a,
            callees_b,
        }
    }

    /// 呼び出し先ドメイン集合の Jaccard 係数。
    pub fn overlap(&self) -> Similarity {
        self.callees_a.jaccard(&self.callees_b)
    }

    /// 先に列挙したほうのチャンクの呼び出し先。
    pub fn callees_a(&self) -> &CalleeDomains {
        &self.callees_a
    }

    /// 後に列挙したほうのチャンクの呼び出し先。
    pub fn callees_b(&self) -> &CalleeDomains {
        &self.callees_b
    }
}
