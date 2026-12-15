//! シグナルを統合して判定する層（計画の Stage 3: 分類）。
//!
//! **このツールの価値がある層。** 判定と同時に、どのシグナルがどちらへ傾けたかを返す
//! （`docs/dryguard-plan.md`「差別化ポイント」）。
//!
//! I/O も LSP の呼び出しも持たない。意味情報はシグナルとして受け取るので、
//! LSP が使えない環境でも判定できる（`rules/architecture.md`「依存方向のルール」）。
//!
//! # シグナル → ラベル
//!
//! **決定木はこのモジュールにしか無い**（`rules/architecture.md`「判定は 1 箇所にだけ
//! 置く」）。シグナルはまず 1 つずつ傾き（[`reason::Lean`]）になり、その傾きだけから
//! ラベルが決まる。**判定も `--explain` の根拠も、同じ 1 組の傾きを読む**（`Leans`）。
//!
//! | シグナル | 共通化する側へ傾く | 共通化しない側へ傾く |
//! |---|---|---|
//! | 構造類似度 | 閾値に届いた | （傾けない。下の表の 1 行目） |
//! | 葉の綴りの違い | （傾けない） | 位置が揃い、綴りの違う葉がある |
//! | 依存先の重なり | 閾値に届いた | 届かなかった |
//! | ディレクトリの隔たり | `SEPARATE_DIRECTORY_STEPS` 段未満 / 同じ宣言 | 段以上 / 別の宣言 |
//! | 型シグネチャ | 単一化可能 | 単一化不能 |
//! | 呼び出し元ドメインの重なり | 閾値に届いた | 届かなかった |
//! | 呼び出し先ドメインの重なり | 閾値に届いた | 届かなかった |
//!
//! 当てる閾値のうち 3 つは外から動く（[`ConfiguredThresholds`]）。段数と呼び出し先の
//! 閾値は定数で、**どのシグナルにどれを当てるかを決めているのは `AppliedThresholds::of` だけ。**
//!
//! **葉の綴りの違いはドメインの一致に使わない。** 置き場所でも使われ方でもなく、
//! 同じドメインの中で「1 つにまとめられるか」を言う材料なので、型シグネチャと同じく
//! 候補側の拒否権として効く（`shared_domain_verdict_of`）。違いが無いことは
//! 共通化してよい証拠ではない（構造類似度 1.0 と同じことしか言っていない）ので傾けない。
//!
//! 傾きからラベルまでは 2 段。まず**ドメインが同じか**を、置き場所（依存先の重なり →
//! ディレクトリの隔たり）で決めてから**呼び出し元・呼び出し先の観測を重ねて**出す
//! （`placement_domain_match_of` → `domain_match_of`）。次にそれと、葉の綴りの違い・
//! 型シグネチャの傾きでラベルを決める（`verdict_of`）。
//!
//! 観測の 2 つは、置き場所に重ねる前に 1 つにまとめる（`observed_domain_match_of`）。
//! **2 つが食い違えば、置き場所が何を言っていても「どちらとも言えない」。**
//!
//! | 構造が似ている | ドメイン | 葉の綴り | 型シグネチャ | ラベル |
//! |---|---|---|---|---|
//! | いいえ | — | — | — | `REVIEW` |
//! | はい | 別 | — | — | `DO-NOT-EXTRACT` |
//! | はい | どちらとも言えない | — | — | `REVIEW` |
//! | はい | 同じ | 違う | — | `REVIEW` |
//! | はい | 同じ | 傾かない | 単一化不能 | `REVIEW` |
//! | はい | 同じ | 傾かない | 単一化可能 | `EXTRACT-CANDIDATE` |
//! | はい | 同じ | 傾かない | 傾かない | 置き場所だけで同じドメインなら `EXTRACT-CANDIDATE`、でなければ `REVIEW` |
//!
//! # 取れなかったシグナルの扱い
//!
//! **どちらへも傾けない。** 取れなかったシグナルは [`reason::Lean::Neither`] になり、
//! ラベルは残りのシグナルだけで決まる。**これは「取れなかったシグナルを既定値で埋めない」
//! （`rules/architecture.md`）に反しない** — 埋めないのは**シグナルの値**のほうで、
//! 値は取れなかった理由を持ったままここへ届く。どのシグナルでも同じ扱いにするため、
//! 傾きを出す関数はどれも「取れなかった」バリアントを `_` の受け皿ではなく
//! **並べて書く**（バリアントを足したときにコンパイルで止まる）。
//!
//! **欠けた数を数えて判定を弱めることはしない。** 弱める規則を足すと、`--explain` が
//! 出す根拠を全部足しても判定を再現できなくなり、`rules/architecture.md`「判定は
//! 1 箇所にだけ置く」が守りたい**根拠と判定の一致**が壊れる。断定
//! （`EXTRACT-CANDIDATE` / `DO-NOT-EXTRACT`）には傾いた根拠が要るので、**傾けないまま
//! 扱っても欠けが増えれば `REVIEW` へ寄る** — 弱めた結果ではなく、証拠が揃わない結果。
//!
//! **例外が 1 つある。** 型シグネチャが取れていないとき、呼び出し元・呼び出し先の観測だけで
//! ドメインを「どちらとも言えない」から「同じ」へ上げたペアは候補に出さない
//! （`stage1_shared_domain_verdict_of`）。これは中立ではなく弱める側の規則で、
//! **hover だけが落ちた環境で判定が緩む側へ動く**のを防ぐために置いてある。

pub mod reason;
pub mod signal;
pub mod verdict;

use crate::classification::reason::{Lean, Reason};
use crate::classification::signal::{
    CalleeDomainOverlap, CallerDomainOverlap, ImportOverlap, LeafDivergence, ModuleSeparation,
    Signals, StructuralSimilarity, TypeSignatureMatch,
};
use crate::classification::verdict::Verdict;
use crate::similarity::Similarity;
use crate::threshold::Threshold;

/// 構造が似ていると見なす類似度の下限。指定が無いときに使う。
///
/// **この値は構造類似度の測り方とセットでしか意味を持たない。** 測り方を変えたら、
/// ここも測り直して決める（`tests/corpus/` の全ペアで旧実装と突き合わせる）。
///
/// Why（0.50）: 正規化トークン列の 3-gram で測ると、`tests/corpus/` の 47 関数すべてを
/// 比べた 1081 ペアのうち 65 ペアがこの値を超えた（`scan` が小さい関数を比べなくなる前の測定）。**素朴な集合 Jaccard で 0.85 を超えていたのと同じ本数**で、
/// 測り方を差し替えても候補に上げる網の細かさが変わらない。
///
/// Why not（0.85 のまま）: 集合 Jaccard は順序も出現回数も落としていたので上位が
/// 1.00 付近に潰れており、0.85 はその分布に対して選んだ値だった。並びを見る測り方では
/// 同じ 0.85 が 4 倍近く厳しくなり、Phase 0 で検出できていた真陽性が消える。
///
/// `--threshold` と `dryguard.toml` の `structural_similarity` が上書きする
/// （[`ConfiguredThresholds`]）。
pub const DEFAULT_STRUCTURAL_SIMILARITY_THRESHOLD: Threshold = Threshold::from_literal(0.50);

/// 依存先を共有していると見なす重なりの下限。指定が無いときに使う。
///
/// 半分以上が共通なら、同じ道具立ての上に書かれていると見る。
/// `dryguard.toml` の `shared_imports` が上書きする（[`ConfiguredThresholds`]）。
const DEFAULT_SHARED_IMPORTS_THRESHOLD: Threshold = Threshold::from_literal(0.5);

/// 呼び出し元を共有していると見なす重なりの下限。指定が無いときに使う。
///
/// 半分以上のドメインが共通なら、同じ機能から使われていると見る。
/// `dryguard.toml` の `shared_caller_domains` が上書きする（[`ConfiguredThresholds`]）。
///
/// **Why not（[`DEFAULT_SHARED_IMPORTS_THRESHOLD`] を使い回す）**: 測っている集合が違う
/// （依存先モジュールと呼び出し元ドメイン）。片方を調整したときに、もう片方まで
/// 黙って動くのを避ける。**設定のキーを 2 つに分けてあるのも同じ理由。**
const DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD: Threshold = Threshold::from_literal(0.5);

/// 呼び出し先を共有していると見なす重なりの下限。
///
/// 半分以上のドメインが共通なら、同じ道具立ての上に書かれていると見る。
///
/// **Why not（[`DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD`] を使い回す）**: 測っている集合が
/// 違う（呼び出し元と呼び出し先）。片方を調整したときに、もう片方まで黙って動くのを避ける。
///
/// **Why not（[`ConfiguredThresholds`] に入れて `dryguard.toml` から動かす）**:
/// 実データで調整したくなった記録がまだ無い（`docs/dryguard-plan.md`「Phase 3」は
/// 調整したくなった項目だけを切り出すとしている）。[`SEPARATE_DIRECTORY_STEPS`] と同じ扱い。
const SHARED_CALLEE_DOMAINS_THRESHOLD: Threshold = Threshold::from_literal(0.5);

/// 別のディレクトリへ下りていると見なす段数。
///
/// 1 段は片方がもう片方のディレクトリの下にある形なので、同じドメインの下位と見る。
/// 2 段になって初めて、双方が共通の親から別のディレクトリへ下りている。
const SEPARATE_DIRECTORY_STEPS: usize = 2;

/// 外から動かせる閾値。`--threshold` と `dryguard.toml` が決める。
///
/// **指定が無ければ既定値**で、その既定値を持つのはこのモジュール
/// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。設定を読む側（`crate::config`）は
/// **書かれていたキーを重ねるだけ**で、書かれていないキーに何を当てるかを知らない。
///
/// **`SEPARATE_DIRECTORY_STEPS` はここに持たない。** 段数は 0.0-1.0 の閾値ではなく
/// （`--threshold <0-1>` の単位と違う）、外から動かしたくなった記録も無い。持たせないことで
/// **設定から段数を動かす呼び出しが書けない**
/// (`rules/coding.md`「不正な状態を型で表現できなくする」)。
///
/// **Why not（3 つを位置引数で受ける）**: どれも同じ [`Threshold`] 型なので、
/// 並びを取り違えても型では落ちない
/// (`rules/coding.md`「スコアと閾値を素の `f64` で混ぜない」と同じ形)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfiguredThresholds {
    structural_similarity: Threshold,
    shared_imports: Threshold,
    shared_caller_domains: Threshold,
}

impl ConfiguredThresholds {
    /// 構造が似ていると見なす類似度の下限。
    ///
    /// 候補ペアの枝刈り（`pipeline`）が判定と同じ値を読むために要る。
    pub fn structural_similarity(self) -> Threshold {
        self.structural_similarity
    }

    /// 構造類似度の閾値を差し替える。
    pub fn with_structural_similarity(self, threshold: Threshold) -> Self {
        Self {
            structural_similarity: threshold,
            ..self
        }
    }

    /// 依存先の重なりの閾値を差し替える。
    pub fn with_shared_imports(self, threshold: Threshold) -> Self {
        Self {
            shared_imports: threshold,
            ..self
        }
    }

    /// 呼び出し元ドメインの重なりの閾値を差し替える。
    pub fn with_shared_caller_domains(self, threshold: Threshold) -> Self {
        Self {
            shared_caller_domains: threshold,
            ..self
        }
    }
}

impl Default for ConfiguredThresholds {
    /// どこからも指定されなかったときに当てる値。
    fn default() -> Self {
        Self {
            structural_similarity: DEFAULT_STRUCTURAL_SIMILARITY_THRESHOLD,
            shared_imports: DEFAULT_SHARED_IMPORTS_THRESHOLD,
            shared_caller_domains: DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD,
        }
    }
}

/// 判定と、その根拠。
///
/// ラベルだけを返さないのは、**根拠が付かない判定はこのツールの価値を満たさない**ため
/// (`docs/dryguard-plan.md`「差別化ポイント」)。
#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    verdict: Verdict,
    reasons: Vec<Reason>,
}

impl Classification {
    /// 判定の結果。
    pub fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// 判定を傾けた根拠。シグナル 1 つにつき 1 件、測った順に並ぶ。
    pub fn reasons(&self) -> &[Reason] {
        &self.reasons
    }
}

/// シグナルを統合して判定する。
///
/// `thresholds` は外から動かせる閾値。どこからも指定されなければ
/// [`ConfiguredThresholds::default`]。
///
/// **シグナルからラベルへの決定木はここにしか無い**
/// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。
pub fn classification_of(signals: &Signals, configured: ConfiguredThresholds) -> Classification {
    let structurally_similar = is_structurally_similar(
        signals.structural_similarity(),
        configured.structural_similarity,
    );
    let thresholds = AppliedThresholds::of(configured);
    let leans = Leans::of(signals, thresholds);
    let placement = placement_domain_match_of(&leans);
    let domain_match = domain_match_of(placement, &leans);

    Classification {
        verdict: verdict_of(structurally_similar, &leans, placement, domain_match),
        reasons: reasons_of(signals, &leans, thresholds),
    }
}

/// シグナル 1 つずつに当てる閾値。
///
/// **傾きを出す側と根拠に載せる側が、同じ 1 つの値を読む。** 定数を 2 箇所から読むと、
/// 片方だけ差し替えたときに `--explain` が**当てていない閾値**を出す
/// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。定数をここに束ねてあるので、
/// どのシグナルにどれを当てるかを決めているのは [`AppliedThresholds::of`] だけ。
#[derive(Debug, Clone, Copy, PartialEq)]
struct AppliedThresholds {
    structural_similarity: Threshold,
    shared_imports: Threshold,
    separate_directory_steps: usize,
    shared_caller_domains: Threshold,
    shared_callee_domains: Threshold,
}

impl AppliedThresholds {
    /// 外から動くのは [`ConfiguredThresholds`] が持つ 3 つ。段数と呼び出し先の閾値は定数。
    fn of(configured: ConfiguredThresholds) -> Self {
        Self {
            structural_similarity: configured.structural_similarity,
            shared_imports: configured.shared_imports,
            separate_directory_steps: SEPARATE_DIRECTORY_STEPS,
            shared_caller_domains: configured.shared_caller_domains,
            shared_callee_domains: SHARED_CALLEE_DOMAINS_THRESHOLD,
        }
    }
}

/// シグナル 1 つずつが判定を傾けた向き。
///
/// **判定も根拠もこれだけを読む。** シグナルから傾きを出すのは 1 ペアにつき 1 度きりで、
/// `verdict_of` 側と [`reasons_of`] 側は同じ値を受け取る。経路ごとに出し直す形にすると、
/// 片方にだけ条件を足したときに **`--explain` が出す根拠と実際の判定が食い違う**
/// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。食い違いが「起きない」ではなく
/// **書けない**ようにしてある。
///
/// 構造類似度が閾値に届いたかは [`is_structurally_similar`] が別に答える。
/// 傾きから読み取れそうに見えるが、閾値未満を `Neither` にしているのは
/// [`structural_similarity_lean_of`] の判断で、**候補かどうかとは別の話**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Leans {
    structural_similarity: Lean,
    leaf_divergence: Lean,
    import_overlap: Lean,
    module_distance: Lean,
    type_signature: Lean,
    caller_domain: Lean,
    callee_domain: Lean,
}

impl Leans {
    /// シグナル一式から、傾きを 1 つずつ出す。
    fn of(signals: &Signals, thresholds: AppliedThresholds) -> Self {
        Self {
            structural_similarity: structural_similarity_lean_of(
                signals.structural_similarity(),
                thresholds.structural_similarity,
            ),
            leaf_divergence: leaf_divergence_lean_of(signals.leaf_divergence()),
            import_overlap: import_overlap_lean_of(
                signals.import_overlap(),
                thresholds.shared_imports,
            ),
            module_distance: module_distance_lean_of(
                signals.module_separation(),
                thresholds.separate_directory_steps,
            ),
            type_signature: type_signature_lean_of(signals.type_signature_match()),
            caller_domain: caller_domain_lean_of(
                signals.caller_domain_overlap(),
                thresholds.shared_caller_domains,
            ),
            callee_domain: callee_domain_lean_of(
                signals.callee_domain_overlap(),
                thresholds.shared_callee_domains,
            ),
        }
    }
}

/// 構造が似ているか・型シグネチャが重なるか・依存ドメインが一致しているかから、ラベルを決める。
///
/// 構造が似ていないペアは、ドメインが食い違っていても `DO-NOT-EXTRACT` にしない。
/// **偶発的な重複と呼べるのは、そもそも共通化したくなるほど似ている場合だけ。**
fn verdict_of(
    structurally_similar: bool,
    leans: &Leans,
    placement: DomainMatch,
    domain_match: DomainMatch,
) -> Verdict {
    if !structurally_similar {
        return Verdict::Review;
    }

    match domain_match {
        DomainMatch::Same => shared_domain_verdict_of(leans, placement),
        DomainMatch::Separate => Verdict::DoNotExtract,
        DomainMatch::Undecidable => Verdict::Review,
    }
}

/// ドメインが一致しているペアのラベル。葉の綴りの違いと型シグネチャが候補側の拒否権を持つ。
///
/// **葉の綴りが違えば、型シグネチャを見ずに `REVIEW`。** 同じ形のまま別の相手へ委譲する
/// 2 つ（`hover_provider` を見る関数と `references_provider` を見る関数）は、型も同じで
/// 単一化できる。違う相手を引数に取り出せばまとめられることもあるので、
/// `DO-NOT-EXTRACT` ではなく人へ回す（単一化不能と同じ扱い）。
///
/// `placement` は Stage 1 だけで出したドメインの一致（[`placement_domain_match_of`]）。
///
/// **単一化できないなら、そのままでは 1 つにまとめられない**ので候補として出さない。
/// 計画が「ここで初めて型シグネチャ単一化可能判定が入り、`EXTRACT-CANDIDATE` 側の
/// 精度が上がる」と言っているのがこの形（`docs/dryguard-plan.md`「Phase 2」）。
///
/// **Why not（`DO-NOT-EXTRACT` にする）**: そちらは「偶発的な重複」を指すラベル
/// (`classification::verdict`)。ドメインが同じなら偶発ではなく、
/// 型を一般化すればまとめられることもある。決めるのは人。
///
/// **Why not（単一化できることを候補側の決め手にする）**: `(Date) => string` のような
/// 汎用の型は別ドメインでもよく重なる。**重なることは必要条件であって、
/// 同じドメインである証拠ではない。**
fn shared_domain_verdict_of(leans: &Leans, placement: DomainMatch) -> Verdict {
    if leans.leaf_divergence == Lean::TowardDoNotExtract {
        return Verdict::Review;
    }

    match leans.type_signature {
        Lean::TowardDoNotExtract => Verdict::Review,
        Lean::TowardExtract => Verdict::ExtractCandidate,
        Lean::Neither => stage1_shared_domain_verdict_of(placement),
    }
}

/// 型シグネチャが取れていないときのラベル。**Stage 1 だけで同じドメインと言えている
/// 場合に限って**候補に出す。
///
/// 呼び出し元・呼び出し先の観測だけで `Undecidable` から `Same` へ上げたペアをここで候補にすると、
/// **単一化できるかを確かめないまま「共通化してよい」と言う**ことになる。
/// これは hover だけが落ちた環境で起きるので、**環境の差で判定が緩む側へ動く**
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
///
/// **Why not（`Separate` 側にも同じ条件を付ける）**: 型シグネチャは
/// 「1 つにまとめられるか」の必要条件で、**偶発的な重複と言うのに要る証拠ではない**
/// （計画の表でも呼び出し元の分布だけで非推奨側に傾く）。誤る向きも違い、
/// 偽の `EXTRACT-CANDIDATE` は間違った抽象化を生むが、偽の `DO-NOT-EXTRACT` は
/// 分離が続くだけ。
fn stage1_shared_domain_verdict_of(placement: DomainMatch) -> Verdict {
    match placement {
        DomainMatch::Same => Verdict::ExtractCandidate,
        DomainMatch::Separate | DomainMatch::Undecidable => Verdict::Review,
    }
}

/// 2 つのチャンクが同じドメインに属しているか。
///
/// `classification` の中だけの中間の値なので公開しない。外へ出すのは
/// ラベルと根拠で、その間の畳み方は判定の内側にある。
///
/// **ドメインそのものではなく、一致しているかどうか**を持つ
/// （`rules/naming.md`「名前と実体を一致させる」）。ドメインを表す値は
/// `semantics::domain::Domain` にある。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DomainMatch {
    /// 同じドメイン。
    Same,
    /// 別のドメイン。
    Separate,
    /// どちらとも言えない。
    Undecidable,
}

/// 置き場所の判定に、実際に誰が使い・何に依存しているかの観測を重ねて、ドメインが同じかを決める。
///
/// **観測で置き換えない。** ディレクトリと依存先は「どこに置かれているか」、
/// 呼び出し元と呼び出し先は「どう使われ・何を使っているか」で、片方がもう片方の
/// 言い換えではない (`rules/naming.md`「`module distance` と `caller domain` を混ぜない」)。
///
/// `placement` は Stage 1 だけで出した判定（[`placement_domain_match_of`]）。
///
/// - 観測が取れなければ、置き場所の判定のまま（LSP が無い環境が通る道）
/// - 観測どうし・観測と置き場所が食い違えば `Undecidable`。**潰さずに人へ回す**
/// - 食い違わなければ観測の側に寄せる
fn domain_match_of(placement: DomainMatch, leans: &Leans) -> DomainMatch {
    let Some(observed) = observed_domain_match_of(leans) else {
        return placement;
    };

    match observed {
        DomainMatch::Undecidable => DomainMatch::Undecidable,
        DomainMatch::Same => match placement {
            DomainMatch::Same | DomainMatch::Undecidable => DomainMatch::Same,
            DomainMatch::Separate => DomainMatch::Undecidable,
        },
        DomainMatch::Separate => match placement {
            DomainMatch::Separate | DomainMatch::Undecidable => DomainMatch::Separate,
            DomainMatch::Same => DomainMatch::Undecidable,
        },
    }
}

/// 呼び出し元と呼び出し先の観測を、1 つのドメインの一致にまとめる。
/// どちらも傾かなければ `None`（観測が無い）。
///
/// **置き場所へ重ねる前にまとめる。** 1 つずつ重ねると、置き場所と片方の観測が食い違って
/// `Undecidable` になった後に、もう片方がそれを一方へ寄せる。**重ねる順で答えが変わる**
/// （置き場所が別・呼び出し元が同じ・呼び出し先が別なら、この順で `Separate`、逆順で
/// `Undecidable`）。
fn observed_domain_match_of(leans: &Leans) -> Option<DomainMatch> {
    match (leans.caller_domain, leans.callee_domain) {
        (Lean::Neither, Lean::Neither) => None,
        (Lean::TowardExtract, Lean::TowardExtract | Lean::Neither)
        | (Lean::Neither, Lean::TowardExtract) => Some(DomainMatch::Same),
        (Lean::TowardDoNotExtract, Lean::TowardDoNotExtract | Lean::Neither)
        | (Lean::Neither, Lean::TowardDoNotExtract) => Some(DomainMatch::Separate),
        (Lean::TowardExtract, Lean::TowardDoNotExtract)
        | (Lean::TowardDoNotExtract, Lean::TowardExtract) => Some(DomainMatch::Undecidable),
    }
}

/// 依存先の重なりとディレクトリの隔たりから、ドメインが同じかを決める。
///
/// **根拠が持つ傾きをそのまま材料にする。** 同じ条件を判定用にもう一度書くと、
/// `--explain` が出す根拠と実際の判定が食い違いうる
/// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。
///
/// 重なりが十分なら隔たりを見ない。同じ道具立てに依存しているなら、ディレクトリが
/// 分かれていても偶発的な重複ではない（`utils/formatDate.ts` と `report/dateHelper.ts` が
/// 計画の出力イメージで `EXTRACT-CANDIDATE` なのがこれ）。
///
/// 逆に**別のドメインと言うには隔たりも要る**。ディレクトリはドメイン境界の代理指標
/// でしかないので、同じディレクトリにあるものを依存先の違いだけで別ドメインと呼ばない。
fn placement_domain_match_of(leans: &Leans) -> DomainMatch {
    match leans.import_overlap {
        Lean::TowardExtract => DomainMatch::Same,
        Lean::Neither => DomainMatch::Undecidable,
        Lean::TowardDoNotExtract => match leans.module_distance {
            Lean::TowardDoNotExtract => DomainMatch::Separate,
            Lean::TowardExtract => DomainMatch::Undecidable,
            Lean::Neither => DomainMatch::Undecidable,
        },
    }
}

/// 構造類似度が閾値に届いているか。測れていなければ届いていない扱いにする。
///
/// `scan` が候補ペアを絞るのにも使う。**同じ条件を呼ぶ側に書き直させない**ため公開する。
/// 書き直すと、`classification` の決定木が「似ている」と見なす範囲と、候補として
/// 拾われる範囲が黙ってずれる（`rules/architecture.md`「判定は 1 箇所にだけ置く」）。
pub fn is_structurally_similar(signal: StructuralSimilarity, threshold: Threshold) -> bool {
    match signal {
        StructuralSimilarity::Measured(similarity) => similarity.is_at_least(threshold),
        StructuralSimilarity::NoTokens => false,
    }
}

/// シグナル 1 つずつを、値と当てた閾値と傾きの組にする。
///
/// **傾きも閾値もここで出し直さない。** 判定が読んだ [`Leans`] と
/// [`AppliedThresholds`] をそのまま組にする
/// (`rules/architecture.md`「判定は 1 箇所にだけ置く」)。
fn reasons_of(signals: &Signals, leans: &Leans, thresholds: AppliedThresholds) -> Vec<Reason> {
    vec![
        Reason::StructuralSimilarity {
            signal: signals.structural_similarity(),
            threshold: thresholds.structural_similarity,
            lean: leans.structural_similarity,
        },
        Reason::LeafDivergence {
            signal: signals.leaf_divergence().clone(),
            lean: leans.leaf_divergence,
        },
        Reason::ImportOverlap {
            signal: signals.import_overlap(),
            threshold: thresholds.shared_imports,
            lean: leans.import_overlap,
        },
        Reason::ModuleDistance {
            signal: signals.module_separation().clone(),
            separate_directory_steps: thresholds.separate_directory_steps,
            lean: leans.module_distance,
        },
        Reason::TypeSignatureMatch {
            signal: signals.type_signature_match(),
            lean: leans.type_signature,
        },
        Reason::CallerDomainOverlap {
            signal: signals.caller_domain_overlap().clone(),
            threshold: thresholds.shared_caller_domains,
            lean: leans.caller_domain,
        },
        Reason::CalleeDomainOverlap {
            signal: signals.callee_domain_overlap().clone(),
            threshold: thresholds.shared_callee_domains,
            lean: leans.callee_domain,
        },
    ]
}

/// 葉の綴りの違いが傾けた向き。違いがあれば共通化しない側、それ以外は傾けない。
///
/// **違いが無くても共通化する側へ傾けない。** 正規化トークン列が一致したことは
/// 構造類似度がすでに言っており、同じ証拠を 2 度数えることになる。
fn leaf_divergence_lean_of(signal: &LeafDivergence) -> Lean {
    match signal {
        LeafDivergence::Diverged(_) => Lean::TowardDoNotExtract,
        LeafDivergence::NoDivergence
        | LeafDivergence::UnalignedTokens
        | LeafDivergence::NoTokens => Lean::Neither,
    }
}

/// 型シグネチャの単一化の可否が傾けた向き。尋ねていない / 測れなければ傾けない。
fn type_signature_lean_of(signal: TypeSignatureMatch) -> Lean {
    match signal {
        TypeSignatureMatch::Unifiable => Lean::TowardExtract,
        TypeSignatureMatch::NotUnifiable => Lean::TowardDoNotExtract,
        TypeSignatureMatch::Unavailable { .. }
        | TypeSignatureMatch::NoName
        | TypeSignatureMatch::NoTypeThere
        | TypeSignatureMatch::UnreadableHover
        | TypeSignatureMatch::ServerStillWorking
        | TypeSignatureMatch::UnreadableSignature
        | TypeSignatureMatch::HoverNotProvided
        | TypeSignatureMatch::NoSignatureReader
        | TypeSignatureMatch::UnopenedTypeName { .. }
        | TypeSignatureMatch::UntracedTypeName { .. }
        | TypeSignatureMatch::SiteDependentSpelling
        | TypeSignatureMatch::OverloadSetMiscounted { .. } => Lean::Neither,
    }
}

/// 呼び出し元ドメインの重なりが傾けた向き。尋ねていない / 測れなければ傾けない。
///
/// `shared_threshold` は呼び出し元を共有していると見なす下限
/// （[`AppliedThresholds::shared_caller_domains`]）。
///
/// **取れなかったバリアントを `_` で受けない。** 受けると、あとで足した「測れた」側の
/// バリアントが黙って `Neither` へ落ちる（module doc「取れなかったシグナルの扱い」）。
fn caller_domain_lean_of(signal: &CallerDomainOverlap, shared_threshold: Threshold) -> Lean {
    let measured = match signal {
        CallerDomainOverlap::Measured(measured) => Some(measured.overlap()),
        CallerDomainOverlap::Unavailable { .. }
        | CallerDomainOverlap::NoName
        | CallerDomainOverlap::ProjectUnrooted { .. }
        | CallerDomainOverlap::OutsideProject { .. }
        | CallerDomainOverlap::ProjectMembershipNotProvided
        | CallerDomainOverlap::NoReferences
        | CallerDomainOverlap::UnclassifiedReference(_)
        | CallerDomainOverlap::UnreadableReferences
        | CallerDomainOverlap::ServerStillWorking
        | CallerDomainOverlap::ReferencesNotProvided
        | CallerDomainOverlap::AmbiguousDomain(_) => None,
    };

    overlap_lean_of(measured, shared_threshold)
}

/// 呼び出し先ドメインの重なりが傾けた向き。尋ねていない / 測れなければ傾けない。
///
/// `shared_threshold` は呼び出し先を共有していると見なす下限
/// （[`AppliedThresholds::shared_callee_domains`]）。
///
/// **依存パッケージしか呼んでいないときも傾けない。** 言語の lib しか呼ばない関数は
/// どこにでもあり、どちらのドメインの証拠にもならない（`semantics::callee_domain`）。
fn callee_domain_lean_of(signal: &CalleeDomainOverlap, shared_threshold: Threshold) -> Lean {
    let measured = match signal {
        CalleeDomainOverlap::Measured(measured) => Some(measured.overlap()),
        CalleeDomainOverlap::Unavailable { .. }
        | CalleeDomainOverlap::NoName
        | CalleeDomainOverlap::NoCallHierarchyItem
        | CalleeDomainOverlap::SeveralCallHierarchyItems { .. }
        | CalleeDomainOverlap::NoCallees
        | CalleeDomainOverlap::OnlyExternalCallees
        | CalleeDomainOverlap::UnreadableCallees
        | CalleeDomainOverlap::ServerStillWorking
        | CalleeDomainOverlap::CallHierarchyNotProvided
        | CalleeDomainOverlap::AmbiguousDomain(_) => None,
    };

    overlap_lean_of(measured, shared_threshold)
}

/// 構造類似度が傾けた向き。
///
/// 閾値未満を `TowardDoNotExtract` にしない。**似ていないことは「共通化するな」ではなく、
/// そもそも候補でないという別の話**で、混ぜると `--explain` が「偶発的な重複だから
/// 共通化しない」と読める根拠を出してしまう。
fn structural_similarity_lean_of(signal: StructuralSimilarity, threshold: Threshold) -> Lean {
    if is_structurally_similar(signal, threshold) {
        return Lean::TowardExtract;
    }
    Lean::Neither
}

/// 依存先の重なりが傾けた向き。測れなければどちらへも傾けない。
///
/// `shared_threshold` は依存先を共有していると見なす下限
/// （[`AppliedThresholds::shared_imports`]）。
fn import_overlap_lean_of(signal: ImportOverlap, shared_threshold: Threshold) -> Lean {
    let measured = match signal {
        ImportOverlap::Measured(overlap) => Some(overlap),
        ImportOverlap::Unavailable(_) => None,
    };

    overlap_lean_of(measured, shared_threshold)
}

/// 集合の重なりが傾けた向き。**測れていなければ傾けない**
/// （module doc「取れなかったシグナルの扱い」）。
///
/// `overlap` はそのシグナルが測れた重なり、`shared_threshold` は共有していると見なす下限。
///
/// **閾値を引数で受ける。** 重なりを測っている集合はシグナルごとに違うので、
/// 1 つの定数へ畳むと片方を調整したときにもう片方まで黙って動く
/// （[`DEFAULT_SHARED_IMPORTS_THRESHOLD`] の Why not と同じ理由）。畳んでいるのは
/// **閾値との比べ方と、測れなかったときの倒れ方**だけ。
fn overlap_lean_of(overlap: Option<Similarity>, shared_threshold: Threshold) -> Lean {
    let Some(overlap) = overlap else {
        return Lean::Neither;
    };

    if overlap.is_at_least(shared_threshold) {
        return Lean::TowardExtract;
    }
    Lean::TowardDoNotExtract
}

/// 2 つのファイルの隔たりが傾けた向き。
///
/// `separate_directory_steps` は別のディレクトリへ下りていると見なす段数
/// （[`AppliedThresholds::separate_directory_steps`]）。**どちらかのファイルが宣言に
/// 当たっていれば段数を見ず**、同じ宣言かどうかで傾ける（宣言が推定に勝つ）。
///
/// 段数も宣言も必ず取れるので `Neither` にはならない。
fn module_distance_lean_of(separation: &ModuleSeparation, separate_directory_steps: usize) -> Lean {
    let distance = match separation {
        ModuleSeparation::Directories(distance) => distance,
        ModuleSeparation::Declared(declared) => {
            if declared.is_same_domain() {
                return Lean::TowardExtract;
            }
            return Lean::TowardDoNotExtract;
        }
    };
    let in_separate_directories = distance.steps() >= separate_directory_steps;

    if in_separate_directories {
        return Lean::TowardDoNotExtract;
    }
    Lean::TowardExtract
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroUsize;
    use std::path::Path;

    use std::path::PathBuf;

    use crate::classification::reason::{Lean, Reason};
    use crate::classification::signal::DeclaredDomains;
    use crate::classification::signal::{
        CalleeDomainOverlap, CallerDomainOverlap, ImportOverlap, MeasuredCalleeDomains,
        MeasuredCallerDomains, SemanticsUnavailable, Signals, StructuralSimilarity,
        TypeSignatureMatch,
    };
    use crate::classification::verdict::Verdict;
    use crate::domain_declaration::DomainDeclarations;
    use crate::domain_declaration::DomainName;
    use crate::semantics::callee_domain::CalleeDomains;
    use crate::semantics::caller_domain::CallerDomains;
    use crate::semantics::resolved_type::UnopenedReason;
    use crate::semantics::type_signature::UntracedReason;
    use crate::similarity::Similarity;
    use crate::syntax::import::ImportsUnavailable;
    use crate::syntax::leaf_divergence::{DivergentLeaf, DivergentLeaves};
    use crate::syntax::module_distance::ModuleDistance;
    use crate::threshold::Threshold;

    fn measured(value: f64) -> Similarity {
        Similarity::new(value).expect("テストが渡す値は 0.0-1.0")
    }

    fn caller_domains(reference_paths: &[&str]) -> CallerDomains {
        let paths: Vec<PathBuf> = reference_paths.iter().map(PathBuf::from).collect();

        CallerDomains::from_reference_paths(&paths, &DomainDeclarations::default())
            .ok()
            .flatten()
            .expect("テストが渡す参照元は 1 件以上")
    }

    /// 呼び出し元が別のドメインに分かれている（重なり 0.00）。
    fn callers_in_separate_domains() -> CallerDomainOverlap {
        CallerDomainOverlap::Measured(MeasuredCallerDomains::new(
            caller_domains(&["src/billing/invoice.ts"]),
            caller_domains(&["src/inventory/stock.ts"]),
        ))
    }

    /// 呼び出し元が同じドメインから来ている（重なり 1.00）。
    fn callers_in_the_same_domain() -> CallerDomainOverlap {
        CallerDomainOverlap::Measured(MeasuredCallerDomains::new(
            caller_domains(&["src/report/monthly.ts"]),
            caller_domains(&["src/report/daily.ts"]),
        ))
    }

    fn callee_domains(callee_paths: &[&str]) -> CalleeDomains {
        let paths: Vec<PathBuf> = callee_paths.iter().map(PathBuf::from).collect();

        CalleeDomains::from_callee_paths(&paths, &DomainDeclarations::default())
            .ok()
            .flatten()
            .expect("テストが渡す呼び出し先は 1 件以上")
    }

    /// 呼び出し先が別のドメインに分かれている（重なり 0.00）。
    fn callees_in_separate_domains() -> CalleeDomainOverlap {
        CalleeDomainOverlap::Measured(MeasuredCalleeDomains::new(
            callee_domains(&["src/billing/invoice.ts"]),
            callee_domains(&["src/inventory/stock.ts"]),
        ))
    }

    /// 呼び出し先が同じドメインにある（重なり 1.00）。
    fn callees_in_the_same_domain() -> CalleeDomainOverlap {
        CalleeDomainOverlap::Measured(MeasuredCalleeDomains::new(
            callee_domains(&["src/utils/formatDate.ts"]),
            callee_domains(&["src/utils/pad.ts"]),
        ))
    }

    /// 呼び出し元を尋ねていない形。呼び出し先だけの効き方を見るテストが使う。
    fn callers_not_asked() -> CallerDomainOverlap {
        CallerDomainOverlap::Unavailable {
            reason: SemanticsUnavailable::NotAsked,
        }
    }

    /// 別のディレクトリにある 2 ファイルの隔たり（2 段）。
    fn separate_directories() -> ModuleDistance {
        ModuleDistance::between(
            Path::new("src/billing/discount.ts"),
            Path::new("src/inventory/reorder.ts"),
        )
    }

    /// 同じディレクトリにある 2 ファイルの隔たり（0 段）。
    fn same_directory() -> ModuleDistance {
        ModuleDistance::between(
            Path::new("src/billing/discount.ts"),
            Path::new("src/billing/invoice.ts"),
        )
    }

    /// 片側ずつの宣言を、宣言した 2 つのドメインにする。どちらかは当たっている。
    fn declared(domain_a: Option<&str>, domain_b: Option<&str>) -> DeclaredDomains {
        let name = |spelling: &str| DomainName::new(spelling).expect("テストが渡す名前は裸のキー");

        DeclaredDomains::new(domain_a.map(name), domain_b.map(name))
            .expect("テストが渡す宣言はどちらかが当たっている")
    }

    /// 構造が似ていて依存先を共有していない組に、宣言を重ねて判定する。
    fn classification_of_declared(
        distance: ModuleDistance,
        declared_domains: DeclaredDomains,
    ) -> Classification {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            distance,
        )
        .with_declared_domains(declared_domains);

        classification_of(&signals, ConfiguredThresholds::default())
    }

    fn leans(classification: &Classification, expected: &Reason) -> bool {
        classification.reasons().contains(expected)
    }

    #[test]
    fn test_classification_of_similar_chunks_sharing_dependencies_is_extract_candidate() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(1.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_similar_chunks_in_separate_directories_without_shared_dependencies_is_do_not_extract()
     {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_similar_chunks_in_the_same_directory_without_shared_dependencies_is_review()
     {
        // 依存先が食い違っていても、同じディレクトリなら別ドメインとは言えない。
        // 上のテストとの違いはディレクトリだけで、そちらは DO-NOT-EXTRACT になる
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            same_directory(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_one_directory_declared_as_two_domains_is_do_not_extract() {
        // 対照は上のテスト（同じディレクトリで宣言が無ければ REVIEW）。宣言が推定に勝つ
        let classification = classification_of_declared(
            same_directory(),
            declared(Some("billing"), Some("inventory")),
        );

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_separate_directories_declared_as_one_domain_is_not_do_not_extract() {
        // 対照は 2 つ上のテスト（別のディレクトリで宣言が無ければ DO-NOT-EXTRACT）。
        // 依存先を共有していないので、置き場所は「どちらとも言えない」まで
        let classification = classification_of_declared(
            separate_directories(),
            declared(Some("billing"), Some("billing")),
        );

        assert_eq!(classification.verdict(), Verdict::Review);
        assert!(
            leans(
                &classification,
                &Reason::ModuleDistance {
                    signal: ModuleSeparation::Declared(declared(Some("billing"), Some("billing"))),
                    separate_directory_steps: SEPARATE_DIRECTORY_STEPS,
                    lean: Lean::TowardExtract,
                }
            ),
            "同じ宣言は共通化する側へ傾く: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_a_declared_file_against_an_undeclared_one_in_its_directory_is_separate()
     {
        // 宣言の名前とディレクトリは一致しない。同じディレクトリでも、宣言に含めなかった
        // ファイルは宣言したドメインの一員ではない
        let classification =
            classification_of_declared(same_directory(), declared(Some("billing"), None));

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_declared_domains_need_at_least_one_declared_side() {
        assert_eq!(DeclaredDomains::new(None, None), None);
    }

    #[test]
    fn test_classification_of_chunks_below_the_threshold_is_review() {
        // ドメインは不一致にしてある。構造が似ていないだけで DO-NOT-EXTRACT に
        // 倒れないことを見る（似ていないペアは、そもそも共通化の候補ではない）
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.2)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_at_the_threshold_is_extract_candidate() {
        // 境界。閾値ちょうどを候補から外すと、指定した閾値そのものが判定に出てこない
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(
                DEFAULT_STRUCTURAL_SIMILARITY_THRESHOLD.value(),
            )),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(1.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_with_a_lowered_threshold_reaches_a_verdict_the_default_would_not() {
        // 既定では届かない類似度を選ぶ。既定と同じ答えになる入力では、
        // 渡した閾値が使われたのか既定が使われたのかが分からない
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.3)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(
            &signals,
            ConfiguredThresholds::default()
                .with_structural_similarity(Threshold::from_literal(0.2)),
        );

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_without_structural_similarity_is_review() {
        // ドメインは不一致。構造類似度が取れないことだけで REVIEW になる
        let signals = Signals::new(
            StructuralSimilarity::NoTokens,
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_without_imports_is_review() {
        // 構造は十分似ていて、距離も離れている。import が取れないことだけで
        // ドメインの一致 / 不一致を決めない
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Unavailable(ImportsUnavailable::NoDeclarations),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_reports_one_reason_for_every_signal() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(1.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.reasons().len(), 7);
    }

    /// 同じ位置の葉が 1 組だけ違う（`hover_provider ↔ references_provider`）。
    fn diverged_leaves() -> LeafDivergence {
        let divergent = DivergentLeaves::new(vec![DivergentLeaf::new(
            "hover_provider",
            "references_provider",
        )])
        .expect("1 組あるので作れる");

        LeafDivergence::Diverged(divergent)
    }

    /// 構造が似ていて依存先も共有し、型シグネチャも単一化できる組に、葉の綴りの違いを重ねる。
    fn classification_of_unifiable_shared_domain(
        leaf_divergence: LeafDivergence,
    ) -> Classification {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(1.0)),
            leaf_divergence,
            ImportOverlap::Measured(measured(1.0)),
            same_directory(),
        )
        .with_semantics(
            TypeSignatureMatch::Unifiable,
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
        );

        classification_of(&signals, ConfiguredThresholds::default())
    }

    #[test]
    fn test_classification_of_a_shared_domain_pair_with_divergent_leaves_is_review() {
        // 型も同じで単一化できるが、同じ形のまま別の相手へ委譲している
        let classification = classification_of_unifiable_shared_domain(diverged_leaves());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_a_shared_domain_pair_that_only_renames_bindings_is_extract_candidate()
    {
        // 対照。付け替えただけなら、違いが無いことは傾けない
        let classification =
            classification_of_unifiable_shared_domain(LeafDivergence::NoDivergence);

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_a_shared_domain_pair_with_unaligned_tokens_is_left_as_it_was() {
        // 揃わないペアは比べていないので、今の判定を動かさない
        let classification =
            classification_of_unifiable_shared_domain(LeafDivergence::UnalignedTokens);

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_a_separate_domain_pair_with_divergent_leaves_stays_do_not_extract() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(1.0)),
            diverged_leaves(),
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_divergent_leaves_without_a_type_signature_is_review() {
        // Stage 1 だけで同じドメインと言えていても、候補に出さない
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(1.0)),
            diverged_leaves(),
            ImportOverlap::Measured(measured(1.0)),
            same_directory(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_leans_divergent_leaves_toward_do_not_extract() {
        let classification = classification_of_unifiable_shared_domain(diverged_leaves());

        assert!(leans(
            &classification,
            &Reason::LeafDivergence {
                signal: diverged_leaves(),
                lean: Lean::TowardDoNotExtract,
            }
        ));
    }

    #[test]
    fn test_classification_does_not_lean_leaves_without_divergence() {
        let classification =
            classification_of_unifiable_shared_domain(LeafDivergence::NoDivergence);

        assert!(leans(
            &classification,
            &Reason::LeafDivergence {
                signal: LeafDivergence::NoDivergence,
                lean: Lean::Neither,
            }
        ));
    }

    /// 構造が似ていて依存先も共有している組（Stage 1 だけなら `EXTRACT-CANDIDATE`）。
    fn signals_of_a_shared_domain() -> Signals {
        Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(1.0)),
            separate_directories(),
        )
    }

    /// 構造が似ていて依存先が食い違い、ディレクトリも分かれている組
    /// （Stage 1 だけなら `DO-NOT-EXTRACT`）。
    fn signals_of_separate_domains() -> Signals {
        Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        )
    }

    #[test]
    fn test_classification_of_a_shared_domain_whose_type_signatures_do_not_unify_is_review() {
        // ドメインは一致している。**そのままでは 1 つにまとめられない**ので、
        // 候補として出さずに人へ回す
        let signals = signals_of_a_shared_domain().with_semantics(
            TypeSignatureMatch::NotUnifiable,
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_a_shared_domain_whose_type_signatures_unify_is_extract_candidate() {
        // 対照は上のテスト。型シグネチャ以外はすべて同じ
        let signals = signals_of_a_shared_domain().with_semantics(
            TypeSignatureMatch::Unifiable,
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_with_an_unusable_lsp_keeps_the_verdict_the_stage1_signals_reach() {
        // サーバを使えないことを「単一化できない」と同じ扱いにすると、環境が悪いだけで
        // 候補が REVIEW に落ちる。上の 2 つと同じ入力で、Stage 2 だけを取れなくしてある
        let signals = signals_of_a_shared_domain().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_callers_in_separate_domains_decides_an_undecidable_placement() {
        // import が無いので Stage 1 だけでは REVIEW。実際に誰が使っているかが
        // 取れて初めて別ドメインと言える
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Unavailable(ImportsUnavailable::NoDeclarations),
            separate_directories(),
        )
        .with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callers_in_separate_domains(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_callers_sharing_a_domain_against_a_separate_placement_is_review() {
        // 置き場所と依存先は別ドメインと言っているのに、使っているのは同じドメイン。
        // **観測で置き換えず、食い違いとして人へ回す**
        // (`rules/naming.md`「置き場所の代理指標を、使われ方の観測で置き換えない」)
        let signals = signals_of_separate_domains().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callers_in_the_same_domain(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_callers_in_separate_domains_against_a_shared_placement_is_review() {
        // 上と逆向きの食い違い。依存先は共有しているが、使っているドメインは分かれている
        let signals = signals_of_a_shared_domain().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callers_in_separate_domains(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    /// 依存先を測れず、呼び出し元だけが同じドメインを指す組。
    ///
    /// Stage 1 だけでは `REVIEW`（置き場所を決められない）。
    fn signals_of_a_caller_only_domain_match() -> Signals {
        Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Unavailable(ImportsUnavailable::NoDeclarations),
            separate_directories(),
        )
    }

    #[test]
    fn test_classification_of_a_caller_only_domain_match_without_a_type_signature_is_review() {
        // 呼び出し元だけで候補へ上げると、**単一化できるかを確かめないまま
        // 「共通化してよい」と言う**ことになる。hover だけが落ちた環境で起きる
        let signals = signals_of_a_caller_only_domain_match().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
            callers_in_the_same_domain(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_a_caller_only_domain_match_with_a_type_signature_is_extract_candidate()
     {
        // 対照は上のテスト。型シグネチャが取れているかどうかだけが違う
        let signals = signals_of_a_caller_only_domain_match()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_in_the_same_domain());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_callers_in_separate_domains_does_not_need_a_type_signature() {
        // 候補側と違い、非推奨側には型シグネチャを求めない。型は「1 つにまとめられるか」の
        // 必要条件であって、偶発的な重複と言うのに要る証拠ではない
        let signals = signals_of_a_caller_only_domain_match().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
            callers_in_separate_domains(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_an_unrooted_project_keeps_the_placement_verdict() {
        // 対照は上のテスト。同じ入力で、呼び出し元が「別ドメイン」と返る代わりに
        // **プロジェクトの印が無くて確かめられない**形にする。確かめられていない
        // 参照元で `DO-NOT-EXTRACT` まで動かすと、揃っていない観測を答えとして出すことになる
        let signals = signals_of_a_caller_only_domain_match().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
            CallerDomainOverlap::ProjectUnrooted {
                markers: vec!["tsconfig.json".to_owned()],
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_a_file_outside_the_project_keeps_the_placement_verdict() {
        // 対照は上のテスト（印が無い場合）。印はあるが**範囲から外れていて確かめられない**形。
        // 印があるからといって参照元が揃うわけではないので、`DO-NOT-EXTRACT` まで動かさない
        let signals = signals_of_a_caller_only_domain_match().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
            CallerDomainOverlap::OutsideProject {
                markers: vec!["tsconfig.json".to_owned()],
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_an_unverifiable_membership_keeps_the_placement_verdict() {
        // 対照は上の 2 つ（印が無い / 範囲外）。**所属を確かめる手立てが無い**形。
        // 参照元は返るかもしれないが揃っているかを言えないので、判定は動かさない
        let signals = signals_of_a_caller_only_domain_match().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::LspUnusable,
            },
            CallerDomainOverlap::ProjectMembershipNotProvided,
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_callees_in_separate_domains_decides_an_undecidable_placement() {
        // import が無いので Stage 1 だけでは REVIEW。呼び出し元の側と同じく、
        // 実際に何へ依存しているかが取れて初めて別ドメインと言える
        let signals = signals_of_a_caller_only_domain_match()
            .with_semantics(
                TypeSignatureMatch::Unavailable {
                    reason: SemanticsUnavailable::LspUnusable,
                },
                callers_not_asked(),
            )
            .with_callee_domain_overlap(callees_in_separate_domains());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_callees_sharing_a_domain_against_a_separate_placement_is_review() {
        // 置き場所は別ドメインと言っているのに、下りている先は同じドメイン。
        // 呼び出し元の側と同じく、**観測で置き換えず食い違いとして人へ回す**
        let signals = signals_of_separate_domains()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_not_asked())
            .with_callee_domain_overlap(callees_in_the_same_domain());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_a_callee_only_domain_match_without_a_type_signature_is_review() {
        // 呼び出し先だけで候補へ上げると、**単一化できるかを確かめないまま
        // 「共通化してよい」と言う**ことになる（呼び出し元だけの場合と同じ）
        let signals = signals_of_a_caller_only_domain_match()
            .with_semantics(
                TypeSignatureMatch::Unavailable {
                    reason: SemanticsUnavailable::LspUnusable,
                },
                callers_not_asked(),
            )
            .with_callee_domain_overlap(callees_in_the_same_domain());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_a_callee_only_domain_match_with_a_type_signature_is_extract_candidate()
     {
        // 対照は上のテスト。型シグネチャが取れているかどうかだけが違う
        let signals = signals_of_a_caller_only_domain_match()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_not_asked())
            .with_callee_domain_overlap(callees_in_the_same_domain());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_callers_and_callees_leaning_apart_is_review() {
        // 置き場所は別ドメイン、呼び出し元は同じドメイン、呼び出し先は別ドメイン。
        // 観測を 1 つずつ置き場所へ重ねると、重ねる順で答えが変わる
        // （呼び出し元 → 呼び出し先の順なら DO-NOT-EXTRACT、逆なら REVIEW）。
        // **観測どうしが食い違えば、置き場所がどちらを言っていても人へ回す**
        let signals = signals_of_separate_domains()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_in_the_same_domain())
            .with_callee_domain_overlap(callees_in_separate_domains());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::Review);
    }

    #[test]
    fn test_classification_of_callers_and_callees_leaning_together_decides_an_undecidable_placement()
     {
        // 対照は上のテスト。置き場所を決められず、観測の 2 つがどちらも同じドメインを指す
        let signals = signals_of_a_caller_only_domain_match()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_in_the_same_domain())
            .with_callee_domain_overlap(callees_in_the_same_domain());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::ExtractCandidate);
    }

    #[test]
    fn test_classification_of_callees_only_in_dependencies_keeps_the_placement_verdict() {
        // 言語の lib しか呼ばない 2 つの関数は、依存先を共有している証拠にならない。
        // 共通化する側へ傾けていれば、置き場所の DO-NOT-EXTRACT と食い違って REVIEW になる
        let signals = signals_of_separate_domains()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_not_asked())
            .with_callee_domain_overlap(CalleeDomainOverlap::OnlyExternalCallees);

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_of_callees_is_not_moved_by_the_caller_domain_threshold() {
        // 共通は 1 ドメイン、合わせて 3 ドメイン（1/3）。呼び出し元の閾値を下げると
        // 呼び出し元の側なら共通化する側へ傾く値。**同じ閾値を読んでいれば**
        // 呼び出し先も共通化する側へ傾く
        let signals = signals_of_a_caller_only_domain_match()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_not_asked())
            .with_callee_domain_overlap(CalleeDomainOverlap::Measured(MeasuredCalleeDomains::new(
                callee_domains(&["src/billing/invoice.ts", "src/utils/pad.ts"]),
                callee_domains(&["src/inventory/stock.ts", "src/utils/pad.ts"]),
            )));

        let classification = classification_of(
            &signals,
            ConfiguredThresholds::default()
                .with_shared_caller_domains(Threshold::from_literal(0.2)),
        );

        assert_eq!(classification.verdict(), Verdict::DoNotExtract);
    }

    #[test]
    fn test_classification_reports_the_threshold_applied_to_the_callee_domain_overlap() {
        let signals = signals_of_separate_domains()
            .with_semantics(TypeSignatureMatch::Unifiable, callers_not_asked())
            .with_callee_domain_overlap(callees_in_separate_domains());

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(leans(
            &classification,
            &Reason::CalleeDomainOverlap {
                signal: callees_in_separate_domains(),
                threshold: SHARED_CALLEE_DOMAINS_THRESHOLD,
                lean: Lean::TowardDoNotExtract,
            }
        ));
    }

    #[test]
    fn test_classification_of_unifiable_type_signatures_leans_that_reason_toward_extract() {
        let signals = signals_of_a_shared_domain().with_semantics(
            TypeSignatureMatch::Unifiable,
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::TypeSignatureMatch {
                    signal: TypeSignatureMatch::Unifiable,
                    lean: Lean::TowardExtract,
                }
            ),
            "単一化できることが候補側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_type_signatures_that_do_not_unify_leans_that_reason_the_other_way() {
        let signals = signals_of_a_shared_domain().with_semantics(
            TypeSignatureMatch::NotUnifiable,
            CallerDomainOverlap::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::TypeSignatureMatch {
                    signal: TypeSignatureMatch::NotUnifiable,
                    lean: Lean::TowardDoNotExtract,
                }
            ),
            "単一化できないことが共通化しない側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_without_asking_the_lsp_leans_the_stage2_reasons_neither_way() {
        let signals = signals_of_a_shared_domain();

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::TypeSignatureMatch {
                    signal: TypeSignatureMatch::Unavailable {
                        reason: SemanticsUnavailable::NotAsked
                    },
                    lean: Lean::Neither,
                }
            ) && leans(
                &classification,
                &Reason::CallerDomainOverlap {
                    signal: CallerDomainOverlap::Unavailable {
                        reason: SemanticsUnavailable::NotAsked
                    },
                    threshold: DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD,
                    lean: Lean::Neither,
                }
            ),
            "尋ねていないシグナルはどちらへも傾けない: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_callers_in_separate_domains_leans_that_reason_toward_do_not_extract()
    {
        let signals = signals_of_separate_domains().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callers_in_separate_domains(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::CallerDomainOverlap {
                    signal: callers_in_separate_domains(),
                    threshold: DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD,
                    lean: Lean::TowardDoNotExtract,
                }
            ),
            "呼び出し元が分かれていることが共通化しない側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_callers_sharing_a_domain_leans_that_reason_toward_extract() {
        // 対照は上のテスト。呼び出し元のドメインだけが違う
        let signals = signals_of_separate_domains().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callers_in_the_same_domain(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::CallerDomainOverlap {
                    signal: callers_in_the_same_domain(),
                    threshold: DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD,
                    lean: Lean::TowardExtract,
                }
            ),
            "同じドメインから呼ばれていることが候補側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_callers_overlapping_at_the_threshold_leans_toward_extract() {
        // 境界。合わせて 2 ドメインのうち 1 つが共通で、重なりは閾値ちょうどの 0.50
        let callers = CallerDomainOverlap::Measured(MeasuredCallerDomains::new(
            caller_domains(&["src/report/monthly.ts", "src/billing/invoice.ts"]),
            caller_domains(&["src/report/daily.ts"]),
        ));
        let signals = signals_of_separate_domains().with_semantics(
            TypeSignatureMatch::Unavailable {
                reason: SemanticsUnavailable::NotAsked,
            },
            callers,
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert_eq!(
            classification.verdict(),
            Verdict::Review,
            "閾値ちょうどを共有している側に数えるので、置き場所の判定と食い違う: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_disjoint_imports_leans_the_import_reason_toward_do_not_extract() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::ImportOverlap {
                    signal: ImportOverlap::Measured(measured(0.0)),
                    threshold: DEFAULT_SHARED_IMPORTS_THRESHOLD,
                    lean: Lean::TowardDoNotExtract,
                }
            ),
            "重なりが無いことが共通化しない側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_shared_imports_leans_the_import_reason_toward_extract() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(1.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::ImportOverlap {
                    signal: ImportOverlap::Measured(measured(1.0)),
                    threshold: DEFAULT_SHARED_IMPORTS_THRESHOLD,
                    lean: Lean::TowardExtract,
                }
            ),
            "同じ依存先を共有していることが候補側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_below_the_threshold_leans_the_similarity_reason_neither_way() {
        // 似ていないことは「共通化するな」ではない。TowardDoNotExtract に倒すと、
        // --explain が「偶発的重複だから共通化しない」と読める根拠を出してしまう
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.2)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::StructuralSimilarity {
                    signal: StructuralSimilarity::Measured(measured(0.2)),
                    threshold: DEFAULT_STRUCTURAL_SIMILARITY_THRESHOLD,
                    lean: Lean::Neither,
                }
            ),
            "閾値未満の構造類似度はどちらへも傾けない: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_far_modules_leans_the_distance_reason_toward_do_not_extract() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::ModuleDistance {
                    signal: ModuleSeparation::Directories(separate_directories()),
                    separate_directory_steps: SEPARATE_DIRECTORY_STEPS,
                    lean: Lean::TowardDoNotExtract,
                }
            ),
            "別のディレクトリにあることが共通化しない側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_of_modules_in_the_same_directory_leans_the_distance_reason_toward_extract()
     {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            same_directory(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::ModuleDistance {
                    signal: ModuleSeparation::Directories(same_directory()),
                    separate_directory_steps: SEPARATE_DIRECTORY_STEPS,
                    lean: Lean::TowardExtract,
                }
            ),
            "同じディレクトリにあることが候補側へ傾けた根拠になる: {:?}",
            classification.reasons()
        );
    }

    #[test]
    fn test_classification_without_imports_leans_the_import_reason_neither_way() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.9)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Unavailable(ImportsUnavailable::NoDeclarations),
            separate_directories(),
        );

        let classification = classification_of(&signals, ConfiguredThresholds::default());

        assert!(
            leans(
                &classification,
                &Reason::ImportOverlap {
                    signal: ImportOverlap::Unavailable(ImportsUnavailable::NoDeclarations),
                    threshold: DEFAULT_SHARED_IMPORTS_THRESHOLD,
                    lean: Lean::Neither,
                }
            ),
            "測れなかったシグナルはどちらへも傾けない: {:?}",
            classification.reasons()
        );
    }

    /// Stage 2 へ届かなかった理由の全バリアント。
    ///
    /// **1 つずつ並べる。** 理由が増えたときに、増えた理由が断定側へ傾いていないかを
    /// 確かめ直す先をここに置く（module doc「取れなかったシグナルの扱い」）。
    const SEMANTICS_UNAVAILABLE_REASONS: [SemanticsUnavailable; 5] = [
        SemanticsUnavailable::NotAsked,
        SemanticsUnavailable::NotACandidate,
        SemanticsUnavailable::DocumentUnopenable,
        SemanticsUnavailable::WorkspaceRootUndecidable,
        SemanticsUnavailable::LspUnusable,
    ];

    /// 単一化の可否を答えていない型シグネチャのシグナルを全部並べる。
    fn unmeasured_type_signature_matches() -> Vec<TypeSignatureMatch> {
        let mut signals: Vec<TypeSignatureMatch> = SEMANTICS_UNAVAILABLE_REASONS
            .into_iter()
            .map(|reason| TypeSignatureMatch::Unavailable { reason })
            .collect();

        signals.extend([
            TypeSignatureMatch::NoName,
            TypeSignatureMatch::NoTypeThere,
            TypeSignatureMatch::UnreadableHover,
            TypeSignatureMatch::ServerStillWorking,
            TypeSignatureMatch::UnreadableSignature,
            TypeSignatureMatch::HoverNotProvided,
            TypeSignatureMatch::NoSignatureReader,
            TypeSignatureMatch::SiteDependentSpelling,
            TypeSignatureMatch::OverloadSetMiscounted {
                counted: NonZeroUsize::MIN,
                found: 0,
            },
        ]);
        signals.extend(
            [
                UnopenedReason::TypeDefinitionNotProvided,
                UnopenedReason::DefinitionNotProvided,
                UnopenedReason::NoDeclarationSite,
                UnopenedReason::NoDefinitionSite,
                UnopenedReason::NoSwiftDefinitionSite,
                UnopenedReason::UnknownSwiftDeclarationScope,
                UnopenedReason::NoJavaDefinitionSite,
                UnopenedReason::UnreadableTypeDefinition,
                UnopenedReason::UnreadableDefinition,
                UnopenedReason::UnreadableDeclaringDocument,
                UnopenedReason::NoSpellingAtDeclaration,
                UnopenedReason::UnreadableDeclarationHover,
                UnopenedReason::ServerStillWorking,
                UnopenedReason::HoverNotProvided,
                UnopenedReason::UnopenableAlias,
                UnopenedReason::CyclicAlias,
                UnopenedReason::AliasExpansionLimit,
                UnopenedReason::UnresolvedAssociatedType,
                UnopenedReason::ImplementationNotProvided,
                UnopenedReason::NoImplementationSite,
                UnopenedReason::UnreadableImplementation,
                UnopenedReason::UnopenableAssociatedType,
                UnopenedReason::UnevaluableArrayLength,
                UnopenedReason::CyclicArrayLength,
                UnopenedReason::ArrayLengthEvaluationLimit,
                UnopenedReason::UnmatchedArrayLength,
            ]
            .into_iter()
            .map(|reason| TypeSignatureMatch::UnopenedTypeName { reason }),
        );
        signals.extend(
            [
                UntracedReason::OmittedTypeAnnotation,
                UntracedReason::UnalignedParameters,
                UntracedReason::NoTracedRecord,
            ]
            .into_iter()
            .map(|reason| TypeSignatureMatch::UntracedTypeName { reason }),
        );

        signals
    }

    /// 重なりを答えていない呼び出し元ドメインのシグナルを全部並べる。
    fn unmeasured_caller_domain_overlaps() -> Vec<CallerDomainOverlap> {
        let markers = vec!["tsconfig.json".to_owned()];
        let mut signals: Vec<CallerDomainOverlap> = SEMANTICS_UNAVAILABLE_REASONS
            .into_iter()
            .map(|reason| CallerDomainOverlap::Unavailable { reason })
            .collect();

        signals.extend([
            CallerDomainOverlap::NoName,
            CallerDomainOverlap::ProjectUnrooted {
                markers: markers.clone(),
            },
            CallerDomainOverlap::OutsideProject { markers },
            CallerDomainOverlap::ProjectMembershipNotProvided,
            CallerDomainOverlap::NoReferences,
            CallerDomainOverlap::UnclassifiedReference(
                crate::semantics::caller_domain::ReferenceSourceError::Unreadable {
                    path: std::path::PathBuf::from("/repo/caller.rs"),
                },
            ),
            CallerDomainOverlap::UnreadableReferences,
            CallerDomainOverlap::ServerStillWorking,
            CallerDomainOverlap::ReferencesNotProvided,
        ]);

        signals
    }

    #[test]
    fn test_classification_of_every_unmeasured_type_signature_leans_that_reason_neither_way() {
        // 残りのシグナルは共通化する側へ揃える。傾いてしまった 1 件が
        // EXTRACT-CANDIDATE を出す側へ効く並びなので、緩む向きで確かめられる
        for signal in unmeasured_type_signature_matches() {
            let signals = Signals::new(
                StructuralSimilarity::Measured(measured(0.9)),
                LeafDivergence::UnalignedTokens,
                ImportOverlap::Measured(measured(1.0)),
                same_directory(),
            )
            .with_semantics(signal, callers_in_the_same_domain());

            let classification = classification_of(&signals, ConfiguredThresholds::default());

            assert!(
                leans(
                    &classification,
                    &Reason::TypeSignatureMatch {
                        signal,
                        lean: Lean::Neither,
                    }
                ),
                "単一化の可否を答えていない型シグネチャが傾いた: {signal:?}"
            );
        }
    }

    #[test]
    fn test_classification_of_every_unmeasured_caller_domain_overlap_leans_that_reason_neither_way()
    {
        for signal in unmeasured_caller_domain_overlaps() {
            let signals = Signals::new(
                StructuralSimilarity::Measured(measured(0.9)),
                LeafDivergence::UnalignedTokens,
                ImportOverlap::Measured(measured(1.0)),
                same_directory(),
            )
            .with_semantics(TypeSignatureMatch::Unifiable, signal.clone());

            let classification = classification_of(&signals, ConfiguredThresholds::default());

            assert!(
                leans(
                    &classification,
                    &Reason::CallerDomainOverlap {
                        signal: signal.clone(),
                        threshold: DEFAULT_SHARED_CALLER_DOMAINS_THRESHOLD,
                        lean: Lean::Neither,
                    }
                ),
                "重なりを答えていない呼び出し元ドメインが傾いた: {signal:?}"
            );
        }
    }
}
