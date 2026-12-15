//! 判定と根拠を、エージェントが読む JSON にする。
//!
//! **判定はしない。** 親モジュールの text 化と同じく、ラベルと根拠を受け取って
//! 並べるだけで、シグナルからラベルを決めるのは `classification` にしか無い
//! （`rules/architecture.md`「判定は 1 箇所にだけ置く」）。
//!
//! **文にしない。** text 側が組み立てる日本語の文はここには出さず、シグナルの値・
//! 取れなかった理由・傾きを**キーと値のまま**出す（`rules/naming.md`「`reason` は
//! 文ではなく構造」）。文にしてから渡すと、読む側は判定に効いた値と向きを
//! 文字列から取り出し直すことになる。
//!
//! **text で出している情報を落とさない。** 理由に付く数値や綴り
//! （オーバーロードの本数・プロジェクトの印・読み取れなかった行）も、
//! 理由のキーと一緒に運ぶ。

use serde_json::{Map, Value, json};

use crate::classification::Classification;
use crate::classification::reason::{Lean, Reason};
use crate::classification::signal::{
    CalleeDomainOverlap, CallerDomainOverlap, ImportOverlap, LeafDivergence, MeasuredCalleeDomains,
    MeasuredCallerDomains, ModuleSeparation, SemanticsUnavailable, StructuralSimilarity,
    TypeSignatureMatch,
};
use crate::domain_declaration::{AmbiguousDomain, DomainName};
use crate::location::Location;
use crate::pipeline::{Scan, SkippedFile};
use crate::report::Explanation;
use crate::semantics::callee_domain::CalleeDomains;
use crate::semantics::caller_domain::CallerDomains;
use crate::semantics::domain::Domain;
use crate::semantics::resolved_type::UnopenedReason;
use crate::semantics::type_signature::UntracedReason;
use crate::syntax::import::ImportsUnavailable;
use crate::threshold::Threshold;

/// 出力の形の版。`compare` と `scan` / `check` の JSON の最上位に `schema_version` として載る。
///
/// **上げるのは読む側が壊れる変更だけ**（キーの削除・改名、値の型・意味の変更、
/// 閉じた語彙への値の増減）。キーの追加と開いた語彙への値の追加では上げない。
/// 線引きと読む側への約束は `docs/json-output.md`、形は `docs/json-output.schema.json` が持ち、
/// スキーマの `schema_version` の `const` とこの値はテストが突き合わせる。
///
/// **Why not（semver の文字列）**: 非破壊の変更で上げないので、読む側が比べるのは
/// 壊れたかどうかの 1 段だけ。整数で足りる。
const JSON_SCHEMA_VERSION: u32 = 1;

/// 最上位に版を載せるキー。
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// シグナルの値が測れたときの `signal status`。
const MEASURED_STATUS: &str = "measured";

/// 尋ねたが測れなかったときの `signal status`。
const UNMEASURABLE_STATUS: &str = "unmeasurable";

/// そもそも尋ねていないときの `signal status`。
const NOT_ASKED_STATUS: &str = "not-asked";

/// 判定が当てた境目を載せるキー。
const THRESHOLD_KEY: &str = "threshold";

/// `signal status` を載せるキー。
const STATUS_KEY: &str = "status";

/// 測れなかった / 尋ねていない理由を載せるキー。
const REASON_KEY: &str = "reason";

/// 1 つのペアの判定と根拠を JSON にする。
///
/// `explanation` は根拠をどこまで出すか（`--explain` が [`Explanation::AllSignals`]）。
/// **text と同じ出し分けをする** — 尋ねなかったシグナルの項目と、当てた閾値は
/// `--explain` のときだけ出る。形式によって出る中身が変わると、
/// **同じ判定を 2 通りの範囲で読むことになる**。
///
/// 最上位に `schema_version`（`JSON_SCHEMA_VERSION`）を載せる。
///
/// 末尾に改行は付けない（呼ぶ側が `println!` で出す）。
pub fn json_of(
    location_a: &Location,
    location_b: &Location,
    classification: &Classification,
    explanation: Explanation,
) -> String {
    let mut value = pair_value_of(location_a, location_b, classification, explanation);
    value[SCHEMA_VERSION_KEY] = json!(JSON_SCHEMA_VERSION);

    format!("{value:#}")
}

/// 走査の結果を JSON にする。
///
/// `explanation` は根拠をどこまで出すか（`--explain` が [`Explanation::AllSignals`]）。
///
/// 候補ペアは [`json_of`] と同じ形で並べる（最上位の `schema_version` だけは出力全体に 1 つ）。
/// **`compare` と `scan` で同じペアの見え方が変わると、片方で見た結果をもう片方で
/// 確かめられない。**
///
/// 飛ばしたファイルと切り出せなかった関数は、**1 件も無くても配列を出す**。
/// text が節ごと消すのは見出しだけの節を読ませないためだが、JSON の読む側は
/// キーの有無で分岐するより空配列を受け取るほうが短い。
///
/// 最上位に `schema_version`（`JSON_SCHEMA_VERSION`）を 1 つだけ載せ、中に並ぶペアには付けない。
/// **同じ値を候補ペアの数だけ並べない** — 版は出力全体で 1 つに決まる。
///
/// 末尾に改行は付けない（呼ぶ側が `println!` で出す）。
pub fn scan_json_of(scan: &Scan, explanation: Explanation) -> String {
    let value = scan_value_of(scan, explanation);

    format!("{value:#}")
}

/// 1 つのペアの判定・位置・根拠・提案。
///
/// **提案も出す。** ラベルから決まるので読む側でも導けるが、text に出ていて
/// JSON に無い項目を作らない（Issue #34「text で出している情報が JSON で落ちない
/// ようにする」）。組み立ては text 側と同じ [`super::suggestion_of`] を使い、
/// **形式ごとに別の文を持たない**。
fn pair_value_of(
    location_a: &Location,
    location_b: &Location,
    classification: &Classification,
    explanation: Explanation,
) -> Value {
    let reasons: Vec<Value> = classification
        .reasons()
        .iter()
        .filter_map(|reason| reason_value_of(reason, explanation))
        .collect();

    json!({
        "verdict": classification.verdict().to_string(),
        "location_a": location_value_of(location_a),
        "location_b": location_value_of(location_b),
        "reasons": reasons,
        "suggestion": super::suggestion_of(classification.verdict()),
    })
}

/// 走査した結果一式。
fn scan_value_of(scan: &Scan, explanation: Explanation) -> Value {
    let candidate_pairs: Vec<Value> = scan
        .candidate_pairs()
        .iter()
        .map(|pair| {
            pair_value_of(
                pair.location_a(),
                pair.location_b(),
                pair.classification(),
                explanation,
            )
        })
        .collect();
    let skipped_files: Vec<Value> = scan
        .skipped_files()
        .iter()
        .map(skipped_file_value_of)
        .collect();
    let unchunkable: Vec<Value> = scan.unchunkable().iter().map(location_value_of).collect();

    json!({
        SCHEMA_VERSION_KEY: JSON_SCHEMA_VERSION,
        "candidate_pairs": candidate_pairs,
        "skipped_files": skipped_files,
        "unchunkable": unchunkable,
        "walked": walked_value_of(scan),
    })
}

/// 走査した量。**候補の数だけでは「見ていないもの」が分からない。**
///
/// **候補ペアの数はここに入れない。** `candidate_pairs` の要素数がそのまま答えで、
/// 同じ数を 2 箇所に置くと片方だけ直したときに食い違う（text が併記しているのは、
/// 読む側が並んだペアを数え直さずに済ませるため）。
///
/// `changed_chunks` は `check --diff` のときだけ出す。`scan` で `null` や 0 を出すと、
/// 差分で絞ったかどうかを読む側が値で見分けることになる。
fn walked_value_of(scan: &Scan) -> Value {
    let mut walked = json!({
        "files": scan.file_count(),
        "chunks": scan.chunk_count(),
        "excluded_test_functions": scan.excluded_test_function_count(),
        "undersized_chunks": scan.undersized_chunk_count(),
        "compared_pairs": scan.compared_pair_count(),
        "pruned_pairs": scan.pruned_pair_count(),
    });
    if let Some(count) = scan.changed_chunk_count() {
        walked["changed_chunks"] = json!(count);
    }
    walked
}

/// ファイルと行。
fn location_value_of(location: &Location) -> Value {
    json!({
        "file": location.path().display().to_string(),
        "line": location.line().get(),
    })
}

/// 飛ばしたファイルと、その理由。
///
/// **`cause` を落とさない。** 読めなかった理由は OS やパーサが返した文でしか
/// 持っておらず、キーに畳むと text より情報が減る。
fn skipped_file_value_of(skipped: &SkippedFile) -> Value {
    match skipped {
        SkippedFile::UnreadableExtension { path } => json!({
            "file": path.display().to_string(),
            "reason": "unreadable-extension",
        }),
        SkippedFile::SourceUnreadable { path, cause } => json!({
            "file": path.display().to_string(),
            "reason": "source-unreadable",
            "cause": cause.to_string(),
        }),
        SkippedFile::SourceUnparsable { path, cause } => json!({
            "file": path.display().to_string(),
            "reason": "source-unparsable",
            "cause": cause.to_string(),
        }),
    }
}

/// 根拠 1 件。尋ねていないシグナルを既定で出さないときだけ `None`。
///
/// **当てた境目のキーはシグナルごとに選ぶ。** モジュール距離だけ `threshold` ではなく
/// `separate_directory_steps` にしてあるのは、**0.0-1.0 の閾値ではなく段数**だから
/// （同じキーに入れると、読む側は重なりの値として読む。text 側が
/// `applied_steps_text_of` を分けているのと同じ理由）。
fn reason_value_of(reason: &Reason, explanation: Explanation) -> Option<Value> {
    match reason {
        Reason::StructuralSimilarity {
            signal,
            threshold,
            lean,
        } => {
            let value = structural_similarity_value_of(*signal);
            let applied = measured_threshold_of(&value, *threshold);

            Some(signal_value_of(
                "structural-similarity",
                value,
                *lean,
                applied,
            ))
        }
        Reason::LeafDivergence { signal, lean } => Some(signal_value_of(
            "leaf-divergence",
            leaf_divergence_value_of(signal, explanation)?,
            *lean,
            None,
        )),
        Reason::ImportOverlap {
            signal,
            threshold,
            lean,
        } => {
            let value = import_overlap_value_of(*signal);
            let applied = explained_threshold_of(&value, *threshold, explanation);

            Some(signal_value_of("import-overlap", value, *lean, applied))
        }
        Reason::ModuleDistance {
            signal,
            separate_directory_steps,
            lean,
        } => {
            let applied = explained_steps_of(signal, *separate_directory_steps, explanation);

            Some(signal_value_of(
                "module-distance",
                module_distance_value_of(signal),
                *lean,
                applied,
            ))
        }
        Reason::TypeSignatureMatch { signal, lean } => Some(signal_value_of(
            "type-signature-match",
            type_signature_value_of(*signal, explanation)?,
            *lean,
            None,
        )),
        Reason::CallerDomainOverlap {
            signal,
            threshold,
            lean,
        } => {
            let value = caller_domain_value_of(signal, explanation)?;
            let applied = explained_threshold_of(&value, *threshold, explanation);

            Some(signal_value_of(
                "caller-domain-overlap",
                value,
                *lean,
                applied,
            ))
        }
        Reason::CalleeDomainOverlap {
            signal,
            threshold,
            lean,
        } => {
            let value = callee_domain_value_of(signal, explanation)?;
            let applied = explained_threshold_of(&value, *threshold, explanation);

            Some(signal_value_of(
                "callee-domain-overlap",
                value,
                *lean,
                applied,
            ))
        }
    }
}

/// どのシグナルが、どの値で、どちらへ傾けたか。
///
/// `applied` は判定が当てた境目（閾値・段数）。付ける条件はシグナルごとに違うので、
/// 呼ぶ側が決めてから渡す。
fn signal_value_of(name: &str, value: Value, lean: Lean, applied: Option<(&str, Value)>) -> Value {
    let mut object = Map::new();
    object.insert("signal".to_owned(), Value::from(name));
    object.insert("value".to_owned(), value);
    object.insert("lean".to_owned(), Value::from(lean_name_of(lean)));

    if let Some((key, applied_value)) = applied {
        object.insert(key.to_owned(), applied_value);
    }

    Value::Object(object)
}

/// 測れたシグナルに当てた閾値。**測れていなければ付けない。**
///
/// 比べていない値に閾値を並べると、比べた結果として読める（text 側の
/// `structural_similarity_text_of` と同じ扱い）。
///
/// **`--explain` を見ない。** `--threshold` で動く唯一の閾値が構造類似度なので、
/// 既定でも出さないと指定がどこに効いたのかを出力から読めない。
fn measured_threshold_of(value: &Value, threshold: Threshold) -> Option<(&'static str, Value)> {
    if value[STATUS_KEY] != MEASURED_STATUS {
        return None;
    }

    Some((THRESHOLD_KEY, json!(threshold.value())))
}

/// `--explain` のときだけ付ける、測れたシグナルに当てた閾値。
///
/// 既定で付けないのは、**ハードコードの閾値は出力を読む側が動かせない**から
/// （text 側の `applied_threshold_text_of` と同じ扱い）。
fn explained_threshold_of(
    value: &Value,
    threshold: Threshold,
    explanation: Explanation,
) -> Option<(&'static str, Value)> {
    match explanation {
        Explanation::AskedSignals => None,
        Explanation::AllSignals => measured_threshold_of(value, threshold),
    }
}

/// `--explain` のときだけ付ける、別のディレクトリと見なした段数。
///
/// **宣言で比べたときは付けない。** 段数を当てていないので、付けると
/// 当てていない閾値を出すことになる（`rules/architecture.md`「判定は 1 箇所にだけ置く」）。
fn explained_steps_of(
    separation: &ModuleSeparation,
    separate_directory_steps: usize,
    explanation: Explanation,
) -> Option<(&'static str, Value)> {
    match (explanation, separation) {
        (Explanation::AskedSignals, _) | (_, ModuleSeparation::Declared(_)) => None,
        (Explanation::AllSignals, ModuleSeparation::Directories(_)) => {
            Some(("separate_directory_steps", json!(separate_directory_steps)))
        }
    }
}

/// 構造類似度の値。測れていなければ、その理由。
///
/// **丸めない値を出す。** text が小数第 2 位までなのは人が読むため
/// （`similarity::Similarity` の `Display`）で、JSON の読む側は閾値との突き合わせを
/// やり直せるほうがよい。
fn structural_similarity_value_of(signal: StructuralSimilarity) -> Value {
    match signal {
        StructuralSimilarity::Measured(similarity) => {
            measured_value_of(vec![("similarity", json!(similarity.value()))])
        }
        StructuralSimilarity::NoTokens => unmeasurable_value_of("no-tokens"),
    }
}

/// 依存先の重なりの値。測れていなければ、その理由。
fn import_overlap_value_of(signal: ImportOverlap) -> Value {
    match signal {
        ImportOverlap::Measured(overlap) => {
            measured_value_of(vec![("overlap", json!(overlap.value()))])
        }
        ImportOverlap::Unavailable(cause) => imports_unavailable_value_of(cause),
    }
}

/// 依存先の集合を作れなかった理由。
fn imports_unavailable_value_of(cause: ImportsUnavailable) -> Value {
    match cause {
        ImportsUnavailable::NoDeclarations => unmeasurable_value_of("no-declarations"),
        ImportsUnavailable::ReboundSpelling => unmeasurable_value_of("rebound-spelling"),
        // **行を落とさない。** 宣言は 1 ファイルに複数あるので、行が無いと
        // 直す先も再現の手がかりも渡せない（`syntax::import::ImportsUnavailable`）
        ImportsUnavailable::UnreadableDeclaration { line } => detailed_unmeasurable_value_of(
            "unreadable-declaration",
            vec![("line", json!(line.get()))],
        ),
    }
}

/// モジュール距離の値。段数も宣言も必ず取れるので、測れなかった形にはならない。
///
/// **それでも `status` を置く。** シグナルごとに `value` の形が変わると、読む側は
/// どのキーを先に見るかをシグナルの名前から分岐することになる。
///
/// 宣言で比べたときは、段数の代わりに両側の宣言の名前を出す。**当たらなかった側は
/// `null`**（宣言が無いことと、名前の綴りを取り違えない）。
fn module_distance_value_of(separation: &ModuleSeparation) -> Value {
    match separation {
        ModuleSeparation::Directories(distance) => {
            measured_value_of(vec![("steps", json!(distance.steps()))])
        }
        ModuleSeparation::Declared(declared) => measured_value_of(vec![
            (
                "declared_domain_a",
                json!(declared.domain_a().map(DomainName::as_str)),
            ),
            (
                "declared_domain_b",
                json!(declared.domain_b().map(DomainName::as_str)),
            ),
        ]),
    }
}

/// 型シグネチャの単一化の可否。尋ねていないだけなら既定で `None`。
///
/// **可否は `status` ではなく値にする。** `unifiable` / `not-unifiable` を `status` に
/// 並べると、**測れたかどうか**と**重なったかどうか**が 1 つのキーに畳まれ、
/// 読む側は「測れた」を確かめるのにシグナルごとの語彙を覚えることになる。
fn type_signature_value_of(signal: TypeSignatureMatch, explanation: Explanation) -> Option<Value> {
    let value = match signal {
        TypeSignatureMatch::Unifiable => measured_value_of(vec![("unifiable", json!(true))]),
        TypeSignatureMatch::NotUnifiable => measured_value_of(vec![("unifiable", json!(false))]),
        TypeSignatureMatch::Unavailable { reason } => {
            semantics_unavailable_value_of(reason, explanation)?
        }
        TypeSignatureMatch::NoName => unmeasurable_value_of("no-name"),
        TypeSignatureMatch::NoTypeThere => unmeasurable_value_of("no-type-there"),
        TypeSignatureMatch::UnreadableHover => unmeasurable_value_of("unreadable-hover"),
        TypeSignatureMatch::ServerStillWorking => unmeasurable_value_of("server-still-working"),
        TypeSignatureMatch::UnreadableSignature => unmeasurable_value_of("unreadable-signature"),
        TypeSignatureMatch::HoverNotProvided => unmeasurable_value_of("hover-not-provided"),
        TypeSignatureMatch::NoSignatureReader => unmeasurable_value_of("no-signature-reader"),
        // 理由の内訳まで運ぶ。**利用者が次にすることが違う**ので、1 つのキーに畳むと
        // 直す先を選べなくなる（`rules/naming.md`「`untraced type name` と
        // `unopened` を混ぜない」）
        TypeSignatureMatch::UnopenedTypeName { reason } => detailed_unmeasurable_value_of(
            "unopened-type-name",
            vec![("unopened", Value::from(unopened_name_of(reason)))],
        ),
        TypeSignatureMatch::UntracedTypeName { reason } => detailed_unmeasurable_value_of(
            "untraced-type-name",
            vec![("untraced", Value::from(untraced_name_of(reason)))],
        ),
        TypeSignatureMatch::SiteDependentSpelling => {
            unmeasurable_value_of("site-dependent-spelling")
        }
        // 本数は測れなかった相手そのもの。**どれだけ足りないのか**を落とさない
        TypeSignatureMatch::OverloadSetMiscounted { counted, found } => {
            detailed_unmeasurable_value_of(
                "overload-set-miscounted",
                vec![("counted", json!(counted.get())), ("found", json!(found))],
            )
        }
    };

    Some(value)
}

/// 呼び出し元ドメインの重なりと分布。尋ねていないだけなら既定で `None`。
fn caller_domain_value_of(signal: &CallerDomainOverlap, explanation: Explanation) -> Option<Value> {
    let value = match signal {
        CallerDomainOverlap::Measured(measured) => measured_caller_domains_value_of(measured),
        CallerDomainOverlap::Unavailable { reason } => {
            semantics_unavailable_value_of(*reason, explanation)?
        }
        CallerDomainOverlap::NoName => unmeasurable_value_of("no-name"),
        // **印の綴りを書き写さない。** サーバごとに決まる情報なので、シグナルが
        // 運んできたものをそのまま出す（`lsp::ServerCommand::project_markers`）
        CallerDomainOverlap::ProjectUnrooted { markers } => detailed_unmeasurable_value_of(
            "project-unrooted",
            vec![("project_markers", json!(markers))],
        ),
        CallerDomainOverlap::OutsideProject { markers } => detailed_unmeasurable_value_of(
            "outside-project",
            vec![("project_markers", json!(markers))],
        ),
        CallerDomainOverlap::ProjectMembershipNotProvided => {
            unmeasurable_value_of("project-membership-not-provided")
        }
        CallerDomainOverlap::NoReferences => unmeasurable_value_of("no-references"),
        CallerDomainOverlap::UnclassifiedReference(cause) => {
            use crate::semantics::caller_domain::ReferenceSourceError;
            let reason = match cause {
                ReferenceSourceError::Unreadable { .. } => "unreadable-reference-source",
                ReferenceSourceError::Unparsable { .. } => "unparsable-reference-source",
                ReferenceSourceError::UnreadableImport { .. } => "unreadable-reference-import",
                ReferenceSourceError::InvalidPosition { .. } => "invalid-reference-position",
            };
            let mut details = vec![("path", json!(cause.path().display().to_string()))];
            match cause {
                ReferenceSourceError::InvalidPosition { position, .. } => {
                    details.push(("line", json!(position.line().get())));
                    details.push(("character", json!(position.character())));
                }
                ReferenceSourceError::UnreadableImport { line, .. } => {
                    details.push(("line", json!(line.get())));
                }
                ReferenceSourceError::Unreadable { .. }
                | ReferenceSourceError::Unparsable { .. } => {}
            }
            detailed_unmeasurable_value_of(reason, details)
        }
        CallerDomainOverlap::UnreadableReferences => unmeasurable_value_of("unreadable-references"),
        CallerDomainOverlap::ServerStillWorking => unmeasurable_value_of("server-still-working"),
        CallerDomainOverlap::ReferencesNotProvided => {
            unmeasurable_value_of("references-not-provided")
        }
        CallerDomainOverlap::AmbiguousDomain(ambiguous) => ambiguous_domain_value_of(ambiguous),
    };

    Some(value)
}

/// 呼び出し先ドメインの重なりと分布。尋ねていないだけなら既定で `None`。
fn callee_domain_value_of(signal: &CalleeDomainOverlap, explanation: Explanation) -> Option<Value> {
    let value = match signal {
        CalleeDomainOverlap::Measured(measured) => measured_callee_domains_value_of(measured),
        CalleeDomainOverlap::Unavailable { reason } => {
            semantics_unavailable_value_of(*reason, explanation)?
        }
        CalleeDomainOverlap::NoName => unmeasurable_value_of("no-name"),
        CalleeDomainOverlap::NoCallHierarchyItem => unmeasurable_value_of("no-call-hierarchy-item"),
        // 数は text にも出している。**どれだけ曖昧だったか**を落とさない
        CalleeDomainOverlap::SeveralCallHierarchyItems { count } => detailed_unmeasurable_value_of(
            "several-call-hierarchy-items",
            vec![("count", json!(count))],
        ),
        CalleeDomainOverlap::NoCallees => unmeasurable_value_of("no-callees"),
        CalleeDomainOverlap::OnlyExternalCallees => unmeasurable_value_of("only-external-callees"),
        CalleeDomainOverlap::UnreadableCallees => unmeasurable_value_of("unreadable-callees"),
        CalleeDomainOverlap::ServerStillWorking => unmeasurable_value_of("server-still-working"),
        CalleeDomainOverlap::CallHierarchyNotProvided => {
            unmeasurable_value_of("call-hierarchy-not-provided")
        }
        CalleeDomainOverlap::AmbiguousDomain(ambiguous) => ambiguous_domain_value_of(ambiguous),
    };

    Some(value)
}

/// 測れた重なりと、両側のドメインごとの呼び出し先の件数。
fn measured_callee_domains_value_of(measured: &MeasuredCalleeDomains) -> Value {
    measured_value_of(vec![
        ("overlap", json!(measured.overlap().value())),
        ("callees_a", callees_value_of(measured.callees_a())),
        ("callees_b", callees_value_of(measured.callees_b())),
    ])
}

/// 片側のドメインごとの呼び出し先の件数。ディレクトリを縮めない理由は
/// [`callers_value_of`] と同じ。
fn callees_value_of(callees: &CalleeDomains) -> Value {
    let per_domain: Vec<Value> = callees
        .callees_per_domain()
        .into_iter()
        .map(|(domain, callees)| {
            json!({
                "domain": domain_value_of(domain),
                "declared": matches!(domain, Domain::Declared(_)),
                "callees": callees,
            })
        })
        .collect();

    Value::Array(per_domain)
}

/// ドメイン 1 つの綴り。宣言の名前か、ディレクトリ。
///
/// どちらだったかは隣の `declared` が持つ。**綴りだけでは見分けられない**
/// （宣言の名前と同じ綴りのディレクトリがありうる）。
fn domain_value_of(domain: &Domain) -> String {
    match domain {
        Domain::Declared(name) => name.to_string(),
        Domain::Directory(directory) => directory.display().to_string(),
    }
}

/// 2 つの宣言に当たったファイルと、その 2 つの名前。
fn ambiguous_domain_value_of(ambiguous: &AmbiguousDomain) -> Value {
    detailed_unmeasurable_value_of(
        "ambiguous-domain",
        vec![
            ("path", json!(ambiguous.path().display().to_string())),
            (
                "domains",
                json!(
                    ambiguous
                        .domains()
                        .iter()
                        .map(DomainName::as_str)
                        .collect::<Vec<_>>()
                ),
            ),
        ],
    )
}

/// 測れた重なりと、両側のドメインごとの件数。
fn measured_caller_domains_value_of(measured: &MeasuredCallerDomains) -> Value {
    measured_value_of(vec![
        ("overlap", json!(measured.overlap().value())),
        ("callers_a", callers_value_of(measured.callers_a())),
        ("callers_b", callers_value_of(measured.callers_b())),
    ])
}

/// 片側のドメインごとの件数。
///
/// **ディレクトリは末尾の 1 段に縮めず、そのまま出す。** 縮めると、別の親の下にある
/// 同名のディレクトリが同じ綴りになり、分布を読み違える。
fn callers_value_of(callers: &CallerDomains) -> Value {
    let per_domain: Vec<Value> = callers
        .references_per_domain()
        .into_iter()
        .map(|(domain, references)| {
            json!({
                "domain": domain_value_of(domain),
                "declared": matches!(domain, Domain::Declared(_)),
                "references": references,
            })
        })
        .collect();

    Value::Array(per_domain)
}

/// 葉の綴りの違い。比べていなければ既定で `None`。
///
/// **違いが無いときも空の配列で出す。** 比べた結果が「無い」なのか比べていないのかを、
/// `status` とキーの有無の両方で読めるようにする。
///
/// **揃わないペアは `not-asked`。** 位置の対応が無いので比べる前提が成り立たず、
/// 候補ペアでないから Stage 2 に尋ねない（`not-a-candidate`）のと同じ形で降りている。
/// `--explain` のときだけ出すのも同じで、既定で出すと構造類似度 1.0 未満のペアすべてに
/// 行が増える。**トークンが無いのは `unmeasurable`** で既定でも出す（構造類似度の
/// `no-tokens` と同じ扱い。比べようとして材料が無かった）。
fn leaf_divergence_value_of(signal: &LeafDivergence, explanation: Explanation) -> Option<Value> {
    let not_asked_reason = match signal {
        LeafDivergence::NoDivergence => {
            return Some(measured_value_of(vec![(
                "divergent_leaves",
                Value::Array(Vec::new()),
            )]));
        }
        LeafDivergence::Diverged(divergent) => {
            let leaves: Vec<Value> = divergent
                .as_slice()
                .iter()
                .map(|leaf| json!({ "a": leaf.spelling_a(), "b": leaf.spelling_b() }))
                .collect();
            return Some(measured_value_of(vec![(
                "divergent_leaves",
                Value::Array(leaves),
            )]));
        }
        LeafDivergence::UnalignedTokens => "unaligned-tokens",
        LeafDivergence::NoTokens => return Some(unmeasurable_value_of("no-tokens")),
    };

    match explanation {
        Explanation::AskedSignals => None,
        Explanation::AllSignals => Some(not_asked_value_of(not_asked_reason)),
    }
}

/// Stage 2 へ届かなかったこと。尋ねていないだけなら既定で `None`。
///
/// **尋ねていないのと測れないを `status` で分ける。** 前者はこちらが降りた話、
/// 後者は届かなかった話で、**利用者が次にすることが違う**
/// （`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」）。
fn semantics_unavailable_value_of(
    reason: SemanticsUnavailable,
    explanation: Explanation,
) -> Option<Value> {
    let value = match reason {
        SemanticsUnavailable::NotAsked => match explanation {
            Explanation::AskedSignals => return None,
            Explanation::AllSignals => not_asked_value_of("stage-1-only"),
        },
        SemanticsUnavailable::NotACandidate => not_asked_value_of("not-a-candidate"),
        SemanticsUnavailable::DocumentUnopenable => unmeasurable_value_of("document-unopenable"),
        SemanticsUnavailable::WorkspaceRootUndecidable => {
            unmeasurable_value_of("workspace-root-undecidable")
        }
        SemanticsUnavailable::LspUnusable => unmeasurable_value_of("lsp-unusable"),
    };

    Some(value)
}

/// 測れたことと、その値。
///
/// `fields` はシグナルごとに違うキーと値（類似度・重なり・段数・単一化の可否）。
fn measured_value_of(fields: Vec<(&str, Value)>) -> Value {
    status_value_of(MEASURED_STATUS, fields)
}

/// 測れなかったことと、その理由。
fn unmeasurable_value_of(reason: &str) -> Value {
    detailed_unmeasurable_value_of(reason, Vec::new())
}

/// 測れなかったことと、その理由と、理由が持つ値。
///
/// `details` は理由ごとに違うキーと値（読み取れなかった行・オーバーロードの本数・
/// プロジェクトの印）。**理由のキーに畳まない**のは、text が出している値を
/// JSON で落とさないため。
fn detailed_unmeasurable_value_of(reason: &str, details: Vec<(&str, Value)>) -> Value {
    let mut fields = vec![(REASON_KEY, Value::from(reason))];
    fields.extend(details);

    status_value_of(UNMEASURABLE_STATUS, fields)
}

/// 尋ねていないことと、その理由。
fn not_asked_value_of(reason: &str) -> Value {
    status_value_of(NOT_ASKED_STATUS, vec![(REASON_KEY, Value::from(reason))])
}

/// `signal status` と、それに続く値。
///
/// **`value` を組み立てるのはここだけ。** どの `signal status` でも同じキーが先頭に来る形を
/// 1 箇所が決めていれば、読む側は `status` を見てから分岐すれば足りる
/// （`rules/naming.md` の `signal status`）。
fn status_value_of(status: &str, fields: Vec<(&str, Value)>) -> Value {
    let mut object = Map::new();
    object.insert(STATUS_KEY.to_owned(), Value::from(status));

    for (key, value) in fields {
        object.insert(key.to_owned(), value);
    }

    Value::Object(object)
}

/// シグナルが判定を傾けた向き。
fn lean_name_of(lean: Lean) -> &'static str {
    match lean {
        Lean::TowardExtract => "toward-extract",
        Lean::TowardDoNotExtract => "toward-do-not-extract",
        Lean::Neither => "neither",
    }
}

/// 比較に残る型名を開けなかった理由。
fn unopened_name_of(reason: UnopenedReason) -> &'static str {
    match reason {
        UnopenedReason::TypeDefinitionNotProvided => "type-definition-not-provided",
        UnopenedReason::DefinitionNotProvided => "definition-not-provided",
        UnopenedReason::NoDeclarationSite => "no-declaration-site",
        UnopenedReason::NoDefinitionSite | UnopenedReason::NoSwiftDefinitionSite => {
            "no-definition-site"
        }
        UnopenedReason::UnknownSwiftDeclarationScope => "unknown-swift-declaration-scope",
        UnopenedReason::NoJavaDefinitionSite => "no-java-definition-site",
        UnopenedReason::UnreadableTypeDefinition => "unreadable-type-definition",
        UnopenedReason::UnreadableDefinition => "unreadable-definition",
        UnopenedReason::UnreadableDeclaringDocument => "unreadable-declaring-document",
        UnopenedReason::NoSpellingAtDeclaration => "no-spelling-at-declaration",
        UnopenedReason::UnreadableDeclarationHover => "unreadable-declaration-hover",
        UnopenedReason::UnreadableTypeNameHover => "unreadable-type-name-hover",
        UnopenedReason::HoverNotProvided => "hover-not-provided",
        UnopenedReason::ServerStillWorking => "server-still-working",
        UnopenedReason::UnopenableAlias => "unopenable-alias",
        UnopenedReason::CyclicAlias => "cyclic-alias",
        UnopenedReason::AliasExpansionLimit => "alias-expansion-limit",
        UnopenedReason::UnresolvedAssociatedType => "unresolved-associated-type",
        UnopenedReason::UnopenableAssociatedType => "unopenable-associated-type",
        UnopenedReason::ImplementationNotProvided => "implementation-not-provided",
        UnopenedReason::NoImplementationSite => "no-implementation-site",
        UnopenedReason::UnreadableImplementation => "unreadable-implementation",
        UnopenedReason::UnevaluableArrayLength => "unevaluable-array-length",
        UnopenedReason::CyclicArrayLength => "cyclic-array-length",
        UnopenedReason::ArrayLengthEvaluationLimit => "array-length-evaluation-limit",
        UnopenedReason::UnmatchedArrayLength => "unmatched-array-length",
    }
}

/// 比較に残る型名を尋ねていない理由。
fn untraced_name_of(reason: UntracedReason) -> &'static str {
    match reason {
        UntracedReason::OmittedTypeAnnotation => "omitted-type-annotation",
        UntracedReason::UnalignedParameters => "unaligned-parameters",
        UntracedReason::NoTracedRecord => "no-traced-record",
        UntracedReason::AmbiguousSimpleName => "ambiguous-simple-name",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use crate::classification::signal::{DeclaredDomains, Signals};
    use crate::classification::verdict::Verdict;
    use crate::classification::{
        ConfiguredThresholds, DEFAULT_STRUCTURAL_SIMILARITY_THRESHOLD, classification_of,
    };
    use crate::domain_declaration::DomainDeclarations;
    use crate::semantics::caller_domain::CallerDomains;
    use crate::similarity::Similarity;
    use crate::syntax::leaf_divergence::{DivergentLeaf, DivergentLeaves};
    use crate::syntax::module_distance::ModuleDistance;
    use crate::test_support::{
        declarations_of, line, location, overload_count, rust_scan_of_fixture, scan_of_fixture,
    };

    /// テストが渡す 0.0-1.0 の値。
    fn measured(value: f64) -> Similarity {
        Similarity::new(value).expect("テストが渡す値は 0.0-1.0")
    }

    /// 別のディレクトリにある 2 ファイルの隔たり（2 段）。
    fn separate_directories() -> ModuleDistance {
        ModuleDistance::between(
            Path::new("src/billing/discount.ts"),
            Path::new("src/inventory/reorder.ts"),
        )
    }

    /// 構造は似ていて依存先が食い違う、Stage 1 だけで組み立てたシグナル。
    fn accidental_duplication() -> Signals {
        Signals::new(
            StructuralSimilarity::Measured(measured(0.91)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        )
    }

    /// 渡したシグナルを既定の閾値で判定した JSON。
    fn json_of_signals(signals: &Signals, explanation: Explanation) -> Value {
        explained_json_of_signals(
            signals,
            DEFAULT_STRUCTURAL_SIMILARITY_THRESHOLD,
            explanation,
        )
    }

    /// 同じ組を、閾値まで指定して判定した JSON。
    fn explained_json_of_signals(
        signals: &Signals,
        threshold: Threshold,
        explanation: Explanation,
    ) -> Value {
        let text = json_of(
            &location("src/billing/discount.ts", 42),
            &location("src/inventory/reorder.ts", 18),
            &classification_of(
                signals,
                ConfiguredThresholds::default().with_structural_similarity(threshold),
            ),
            explanation,
        );

        serde_json::from_str(&text).expect("組み立てた綴りは JSON として読み直せる")
    }

    /// 名前で引いた根拠 1 件。
    ///
    /// # Panics
    ///
    /// その名前の根拠が出ていないとき。出ていないことを確かめるテストは
    /// [`signal_names_of`] を使う。
    fn reason_of(json: &Value, signal: &str) -> Value {
        let reasons = json["reasons"]
            .as_array()
            .expect("根拠は配列で出る")
            .iter()
            .find(|reason| reason["signal"] == signal)
            .cloned();

        let Some(reason) = reasons else {
            panic!("{signal} の根拠が出ている: {json:#}");
        };
        reason
    }

    /// 出ている根拠のシグナル名。
    fn signal_names_of(json: &Value) -> Vec<&str> {
        json["reasons"]
            .as_array()
            .expect("根拠は配列で出る")
            .iter()
            .map(|reason| {
                reason["signal"]
                    .as_str()
                    .expect("根拠のシグナル名は文字列で出る")
            })
            .collect()
    }

    #[test]
    fn test_json_of_reference_source_failures_preserves_the_reason_and_path() {
        use crate::semantics::caller_domain::ReferenceSourceError;
        let path = PathBuf::from("/repo/src/caller.rs");
        let position = crate::source_position::SourcePosition::from_lsp_position(
            lsp_types::Position::new(3, 7),
        );
        for (cause, expected) in [
            (
                ReferenceSourceError::Unreadable { path: path.clone() },
                "unreadable-reference-source",
            ),
            (
                ReferenceSourceError::Unparsable { path: path.clone() },
                "unparsable-reference-source",
            ),
            (
                ReferenceSourceError::InvalidPosition {
                    path: path.clone(),
                    position,
                },
                "invalid-reference-position",
            ),
            (
                ReferenceSourceError::UnreadableImport {
                    path: path.clone(),
                    line: crate::line_number::LineNumber::from_index(3),
                },
                "unreadable-reference-import",
            ),
        ] {
            let signals = accidental_duplication().with_semantics(
                TypeSignatureMatch::NoName,
                CallerDomainOverlap::UnclassifiedReference(cause),
            );
            let json = json_of_signals(&signals, Explanation::AskedSignals);
            let value = &reason_of(&json, "caller-domain-overlap")["value"];
            assert_eq!(value["status"], "unmeasurable");
            assert_eq!(value["reason"], expected);
            assert_eq!(value["path"], "/repo/src/caller.rs");
            if expected == "invalid-reference-position" {
                assert_eq!(value["line"], 4);
                assert_eq!(value["character"], 7);
            }
            if expected == "unreadable-reference-import" {
                assert_eq!(value["line"], 4);
                assert_eq!(value["character"], Value::Null);
            }
        }
    }

    #[test]
    fn test_json_of_reports_the_verdict_with_the_same_label_as_the_text() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        assert_eq!(json["verdict"], "DO-NOT-EXTRACT");
    }

    #[test]
    fn test_json_of_reports_both_locations_as_a_file_and_a_line() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        assert_eq!(json["location_a"]["file"], "src/billing/discount.ts");
        assert_eq!(json["location_a"]["line"], 42);
        assert_eq!(json["location_b"]["file"], "src/inventory/reorder.ts");
        assert_eq!(json["location_b"]["line"], 18);
    }

    #[test]
    fn test_json_of_reports_the_same_suggestion_as_the_text() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        assert_eq!(
            json["suggestion"],
            "偶発的な重複の可能性が高い。共通化せず分離を維持する。"
        );
    }

    #[test]
    fn test_json_of_reports_a_measured_signal_with_its_value_and_lean() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        let reason = reason_of(&json, "structural-similarity");
        assert_eq!(reason["value"]["status"], "measured");
        assert_eq!(reason["value"]["similarity"], 0.91);
        assert_eq!(reason["lean"], "toward-extract");
    }

    #[test]
    fn test_json_of_without_explain_still_reports_the_structural_similarity_threshold() {
        // 既定は 0.50 なので、既定と違う閾値を渡さないと指定が効いたか分からない
        let json = explained_json_of_signals(
            &accidental_duplication(),
            Threshold::from_literal(0.75),
            Explanation::AskedSignals,
        );

        assert_eq!(reason_of(&json, "structural-similarity")["threshold"], 0.75);
    }

    #[test]
    fn test_json_of_with_an_unmeasurable_structural_similarity_omits_the_threshold() {
        // 対照は上のテスト。測れているペアでは同じキーが出る
        let signals = Signals::new(
            StructuralSimilarity::NoTokens,
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let reason = reason_of(&json, "structural-similarity");
        assert_eq!(reason["value"]["status"], "unmeasurable");
        assert_eq!(reason["value"]["reason"], "no-tokens");
        assert!(
            reason.get("threshold").is_none(),
            "比べていない値に閾値を並べない: {reason:#}"
        );
    }

    #[test]
    fn test_json_of_without_explain_omits_the_threshold_of_a_hardcoded_signal() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        let reason = reason_of(&json, "import-overlap");
        assert_eq!(reason["value"]["overlap"], 0.0);
        assert!(
            reason.get("threshold").is_none(),
            "動かせない閾値は既定では出さない: {reason:#}"
        );
    }

    #[test]
    fn test_json_of_with_explain_reports_the_threshold_of_a_hardcoded_signal() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AllSignals);

        assert!(
            reason_of(&json, "import-overlap")["threshold"].is_number(),
            "--explain は当てた閾値まで出す: {json:#}"
        );
    }

    #[test]
    fn test_json_of_with_explain_reports_the_steps_it_counted_as_separate() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AllSignals);

        let reason = reason_of(&json, "module-distance");
        assert_eq!(reason["value"]["steps"], 2);
        assert!(
            reason["separate_directory_steps"].is_number(),
            "段数は閾値とは別のキーで出る: {reason:#}"
        );
        assert!(
            reason.get("threshold").is_none(),
            "0.0-1.0 の閾値と同じキーに入れない: {reason:#}"
        );
    }

    /// 呼び出し先が別のドメインに分かれている組を、既定の閾値で判定した JSON。
    fn json_of_callees_in_separate_domains(explanation: Explanation) -> Value {
        let paths_a = [
            PathBuf::from("/repo/src/billing/invoice.ts"),
            PathBuf::from("/repo/src/billing/rate.ts"),
        ];
        let paths_b = [PathBuf::from("/repo/src/inventory/stock.ts")];
        let (Some(callees_a), Some(callees_b)) = (
            CalleeDomains::from_callee_paths(&paths_a, &DomainDeclarations::default())
                .ok()
                .flatten(),
            CalleeDomains::from_callee_paths(&paths_b, &DomainDeclarations::default())
                .ok()
                .flatten(),
        ) else {
            panic!("テストが渡す呼び出し先は 1 件以上");
        };
        let signals = accidental_duplication()
            .with_semantics(
                TypeSignatureMatch::NoName,
                CallerDomainOverlap::NoReferences,
            )
            .with_callee_domain_overlap(CalleeDomainOverlap::Measured(MeasuredCalleeDomains::new(
                callees_a, callees_b,
            )));

        json_of_signals(&signals, explanation)
    }

    #[test]
    fn test_json_of_reports_the_callee_domains_of_both_sides() {
        let json = json_of_callees_in_separate_domains(Explanation::AskedSignals);

        let reason = reason_of(&json, "callee-domain-overlap");
        assert_eq!(reason["value"]["overlap"], 0.0);
        assert_eq!(
            reason["value"]["callees_a"][0]["domain"],
            "/repo/src/billing"
        );
        assert_eq!(reason["value"]["callees_a"][0]["callees"], 2);
        assert_eq!(
            reason["value"]["callees_b"][0]["domain"],
            "/repo/src/inventory"
        );
        assert_eq!(reason["lean"], "toward-do-not-extract");
    }

    #[test]
    fn test_json_of_with_explain_reports_the_threshold_of_the_callee_domain_overlap() {
        // 対照は上のテスト（既定）。呼び出し先の閾値は外から動かせないので、
        // 既定では出さない
        let asked = json_of_callees_in_separate_domains(Explanation::AskedSignals);
        let explained = json_of_callees_in_separate_domains(Explanation::AllSignals);

        assert!(
            reason_of(&asked, "callee-domain-overlap")
                .get("threshold")
                .is_none(),
            "動かせない閾値は既定では出さない: {asked:#}"
        );
        assert_eq!(
            reason_of(&explained, "callee-domain-overlap")["threshold"],
            0.5
        );
    }

    #[test]
    fn test_json_of_several_call_hierarchy_items_keeps_how_many_came_back() {
        let signals = accidental_duplication()
            .with_semantics(
                TypeSignatureMatch::NoName,
                CallerDomainOverlap::NoReferences,
            )
            .with_callee_domain_overlap(CalleeDomainOverlap::SeveralCallHierarchyItems {
                count: 3,
            });

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "callee-domain-overlap")["value"].clone();
        assert_eq!(value["status"], "unmeasurable");
        assert_eq!(value["reason"], "several-call-hierarchy-items");
        assert_eq!(value["count"], 3);
    }

    #[test]
    fn test_json_of_only_external_callees_is_not_no_callees() {
        let signals = accidental_duplication()
            .with_semantics(
                TypeSignatureMatch::NoName,
                CallerDomainOverlap::NoReferences,
            )
            .with_callee_domain_overlap(CalleeDomainOverlap::OnlyExternalCallees);

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        assert_eq!(
            reason_of(&json, "callee-domain-overlap")["value"]["reason"],
            "only-external-callees"
        );
    }

    #[test]
    fn test_json_of_without_explain_omits_a_signal_it_did_not_ask_for() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        let names = signal_names_of(&json);
        assert!(
            names.contains(&"structural-similarity"),
            "尋ねたシグナルは出る: {names:?}"
        );
        assert!(
            !names.contains(&"type-signature-match"),
            "尋ねていないシグナルは既定では出さない: {names:?}"
        );
    }

    #[test]
    fn test_json_of_with_explain_reports_a_signal_it_did_not_ask_for_as_not_asked() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AllSignals);

        let reason = reason_of(&json, "type-signature-match");
        assert_eq!(reason["value"]["status"], "not-asked");
        assert_eq!(reason["value"]["reason"], "stage-1-only");
    }

    #[test]
    fn test_json_of_reports_a_unifiable_type_signature_as_a_measured_value() {
        let signals = accidental_duplication().with_semantics(
            TypeSignatureMatch::Unifiable,
            CallerDomainOverlap::NoReferences,
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let reason = reason_of(&json, "type-signature-match");
        assert_eq!(reason["value"]["status"], "measured");
        assert_eq!(reason["value"]["unifiable"], true);
    }

    #[test]
    fn test_json_of_reports_a_missing_signature_reader_apart_from_an_unreadable_signature() {
        let reason_for = |signal| {
            let signals =
                accidental_duplication().with_semantics(signal, CallerDomainOverlap::NoReferences);
            let json = json_of_signals(&signals, Explanation::AskedSignals);
            reason_of(&json, "type-signature-match")["value"].clone()
        };

        let missing = reason_for(TypeSignatureMatch::NoSignatureReader);

        assert_eq!(missing["status"], "unmeasurable");
        assert_eq!(missing["reason"], "no-signature-reader");
        // 対照。同じ綴りで出すと、読む側は綴りを返したサーバを疑いに行く
        assert_eq!(
            reason_for(TypeSignatureMatch::UnreadableSignature)["reason"],
            "unreadable-signature"
        );
    }

    #[test]
    fn test_json_of_names_the_request_the_server_did_not_provide() {
        // 対照は typeDefinition。Rust は definition を尋ねるので、同じ綴りで出すと
        // 利用者は提供されている問い合わせを確かめに行くことになる
        let json_for = |reason| {
            let signals = accidental_duplication().with_semantics(
                TypeSignatureMatch::UnopenedTypeName { reason },
                CallerDomainOverlap::NoReferences,
            );
            let json = json_of_signals(&signals, Explanation::AskedSignals);
            reason_of(&json, "type-signature-match")["value"]["unopened"].clone()
        };

        assert_eq!(
            json_for(UnopenedReason::DefinitionNotProvided),
            "definition-not-provided"
        );
        assert_eq!(
            json_for(UnopenedReason::TypeDefinitionNotProvided),
            "type-definition-not-provided"
        );
        assert_eq!(
            json_for(UnopenedReason::UnreadableDefinition),
            "unreadable-definition"
        );
        assert_eq!(
            json_for(UnopenedReason::NoDefinitionSite),
            "no-definition-site"
        );
        assert_eq!(
            json_for(UnopenedReason::NoSwiftDefinitionSite),
            "no-definition-site"
        );
        assert_eq!(
            json_for(UnopenedReason::UnknownSwiftDeclarationScope),
            "unknown-swift-declaration-scope"
        );
        assert_eq!(
            json_for(UnopenedReason::NoJavaDefinitionSite),
            "no-java-definition-site"
        );
    }

    #[test]
    fn test_json_of_distinguishes_type_expansion_failures() {
        for (reason, name) in [
            (UnopenedReason::CyclicAlias, "cyclic-alias"),
            (UnopenedReason::AliasExpansionLimit, "alias-expansion-limit"),
            (
                UnopenedReason::UnresolvedAssociatedType,
                "unresolved-associated-type",
            ),
            (
                UnopenedReason::UnopenableAssociatedType,
                "unopenable-associated-type",
            ),
            (
                UnopenedReason::ImplementationNotProvided,
                "implementation-not-provided",
            ),
            (
                UnopenedReason::NoImplementationSite,
                "no-implementation-site",
            ),
            (
                UnopenedReason::UnreadableImplementation,
                "unreadable-implementation",
            ),
            (
                UnopenedReason::UnevaluableArrayLength,
                "unevaluable-array-length",
            ),
            (UnopenedReason::CyclicArrayLength, "cyclic-array-length"),
            (
                UnopenedReason::ArrayLengthEvaluationLimit,
                "array-length-evaluation-limit",
            ),
            (
                UnopenedReason::UnmatchedArrayLength,
                "unmatched-array-length",
            ),
        ] {
            let signals = accidental_duplication().with_semantics(
                TypeSignatureMatch::UnopenedTypeName { reason },
                CallerDomainOverlap::NoReferences,
            );
            let json = json_of_signals(&signals, Explanation::AskedSignals);
            let value = &reason_of(&json, "type-signature-match")["value"];
            assert_eq!(value["status"], "unmeasurable");
            assert_eq!(value["unopened"], name);
        }
    }

    #[test]
    fn test_json_of_keeps_the_line_of_an_import_declaration_it_could_not_read() {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(0.91)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Unavailable(ImportsUnavailable::UnreadableDeclaration {
                line: line(12),
            }),
            separate_directories(),
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "import-overlap")["value"].clone();
        assert_eq!(value["reason"], "unreadable-declaration");
        assert_eq!(value["line"], 12);
    }

    #[test]
    fn test_json_of_keeps_both_overload_counts_it_could_not_line_up() {
        let signals = accidental_duplication().with_semantics(
            TypeSignatureMatch::OverloadSetMiscounted {
                counted: overload_count(3),
                found: 1,
            },
            CallerDomainOverlap::NoReferences,
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "type-signature-match")["value"].clone();
        assert_eq!(value["reason"], "overload-set-miscounted");
        assert_eq!(value["counted"], 3);
        assert_eq!(value["found"], 1);
    }

    #[test]
    fn test_json_of_keeps_the_project_markers_the_server_looked_for() {
        let signals = accidental_duplication().with_semantics(
            TypeSignatureMatch::NoName,
            CallerDomainOverlap::ProjectUnrooted {
                markers: vec!["tsconfig.json".to_owned(), "jsconfig.json".to_owned()],
            },
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "caller-domain-overlap")["value"].clone();
        assert_eq!(value["reason"], "project-unrooted");
        assert_eq!(value["project_markers"][0], "tsconfig.json");
        assert_eq!(value["project_markers"][1], "jsconfig.json");
    }

    #[test]
    fn test_json_of_reports_the_caller_domains_of_both_sides() {
        let paths_a = [PathBuf::from("/repo/src/billing/invoice.ts")];
        let paths_b = [PathBuf::from("/repo/src/inventory/stock.ts")];
        let (Some(callers_a), Some(callers_b)) = (
            CallerDomains::from_reference_paths(&paths_a, &DomainDeclarations::default())
                .ok()
                .flatten(),
            CallerDomains::from_reference_paths(&paths_b, &DomainDeclarations::default())
                .ok()
                .flatten(),
        ) else {
            panic!("テストが渡す参照元は 1 件以上");
        };
        let signals = accidental_duplication().with_semantics(
            TypeSignatureMatch::NoName,
            CallerDomainOverlap::Measured(MeasuredCallerDomains::new(callers_a, callers_b)),
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "caller-domain-overlap")["value"].clone();
        assert_eq!(value["overlap"], 0.0);
        assert_eq!(value["callers_a"][0]["domain"], "/repo/src/billing");
        assert_eq!(value["callers_a"][0]["declared"], false);
        assert_eq!(value["callers_a"][0]["references"], 1);
        assert_eq!(value["callers_b"][0]["domain"], "/repo/src/inventory");
    }

    /// `tests/fixtures/` 配下のディレクトリを走査した JSON。
    fn scan_json_of_fixture(relative_path: &str) -> Value {
        let scan = scan_of_fixture(relative_path, ConfiguredThresholds::default());
        let text = scan_json_of(&scan, Explanation::AskedSignals);

        serde_json::from_str(&text).expect("組み立てた綴りは JSON として読み直せる")
    }

    #[test]
    fn test_scan_json_of_lists_a_candidate_pair_in_the_same_shape_as_compare() {
        let json = scan_json_of_fixture("scan");

        let pair = json["candidate_pairs"][0].clone();
        assert_eq!(pair["verdict"], "DO-NOT-EXTRACT");
        assert!(
            pair["location_a"]["file"]
                .as_str()
                .unwrap_or_default()
                .ends_with("billing/discount.ts"),
            "候補ペアの位置が compare と同じ形で出る: {pair:#}"
        );
        assert_eq!(pair["location_a"]["line"], 3);
    }

    #[test]
    fn test_scan_json_of_reports_how_much_of_the_codebase_it_walked() {
        let json = scan_json_of_fixture("scan");

        let walked = json["walked"].clone();
        assert_eq!(walked["files"], 8);
        assert_eq!(walked["chunks"], 6);
        assert_eq!(walked["compared_pairs"], 14);
        assert_eq!(walked["pruned_pairs"], 3);
    }

    #[test]
    fn test_scan_json_of_a_whole_scan_has_no_changed_chunk_count() {
        // 出すのは `check --diff` のときだけ（出る側は tests/check.rs）。scan で 0 を出すと
        // 「変わったチャンクが無かった」と読める
        let json = scan_json_of_fixture("scan");

        assert!(
            json["walked"].get("changed_chunks").is_none(),
            "scan は差分で絞らない: {}",
            json["walked"]
        );
    }

    #[test]
    fn test_scan_json_of_reports_the_test_functions_it_left_out() {
        let text = scan_json_of(
            &rust_scan_of_fixture("rust-tests"),
            Explanation::AskedSignals,
        );
        let json: Value =
            serde_json::from_str(&text).expect("組み立てた綴りは JSON として読み直せる");

        assert_eq!(json["walked"]["excluded_test_functions"], 2);
    }

    #[test]
    fn test_scan_json_of_a_walk_without_test_functions_reports_zero_left_out() {
        // text と違い、キーは常に置く。読む側がキーの有無で分岐せずに済む
        let json = scan_json_of_fixture("scan");

        assert_eq!(json["walked"]["excluded_test_functions"], 0);
    }

    #[test]
    fn test_scan_json_of_reports_the_undersized_chunks_it_left_out() {
        let text = scan_json_of(
            &rust_scan_of_fixture("rust-undersized"),
            Explanation::AskedSignals,
        );
        let json: Value =
            serde_json::from_str(&text).expect("組み立てた綴りは JSON として読み直せる");

        assert_eq!(json["walked"]["undersized_chunks"], 2);
        assert_eq!(json["walked"]["chunks"], 2);
    }

    #[test]
    fn test_scan_json_of_reports_a_file_it_could_not_read_with_its_cause() {
        let json = scan_json_of_fixture("scan-skipped");

        let skipped = json["skipped_files"][0].clone();
        assert!(
            skipped["file"]
                .as_str()
                .unwrap_or_default()
                .ends_with("not-utf8.ts"),
            "どのファイルを飛ばしたかが出る: {skipped:#}"
        );
        assert_eq!(skipped["reason"], "source-unreadable");
        assert!(
            skipped["cause"].is_string(),
            "読めなかった理由まで出る: {skipped:#}"
        );
    }

    #[test]
    fn test_scan_json_of_reports_a_function_it_could_not_chunk() {
        let json = scan_json_of_fixture("scan-skipped");

        let unchunkable = json["unchunkable"][0].clone();
        assert!(
            unchunkable["file"]
                .as_str()
                .unwrap_or_default()
                .ends_with("unterminated.ts"),
            "どの関数を飛ばしたかが出る: {unchunkable:#}"
        );
        assert_eq!(unchunkable["line"], 1);
    }

    #[test]
    fn test_scan_json_of_without_anything_skipped_reports_empty_arrays() {
        // 対照は上の 2 つ。飛ばしたものがある走査では同じキーに要素が並ぶ
        let json = scan_json_of_fixture("scan");

        assert_eq!(json["skipped_files"].as_array().map(Vec::len), Some(0));
        assert_eq!(json["unchunkable"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn test_json_of_reports_a_declared_caller_domain_by_its_name() {
        // 対照は上のテスト（宣言が無ければディレクトリで、declared は false）
        let declarations = declarations_of(&[
            ("billing", &["src/**/invoice*.ts"]),
            ("inventory", &["src/**/product*.ts"]),
        ]);
        let callers = |path: &str| {
            CallerDomains::from_reference_paths(&[PathBuf::from(path)], &declarations)
                .expect("宣言は食い違わない")
                .expect("参照元は 1 件")
        };
        let signals = accidental_duplication().with_semantics(
            TypeSignatureMatch::NoName,
            CallerDomainOverlap::Measured(MeasuredCallerDomains::new(
                callers("/repo/src/services/invoiceService.ts"),
                callers("/repo/src/services/productService.ts"),
            )),
        );

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "caller-domain-overlap")["value"].clone();
        assert_eq!(value["callers_a"][0]["domain"], "billing");
        assert_eq!(value["callers_a"][0]["declared"], true);
        assert_eq!(value["callers_b"][0]["domain"], "inventory");
    }

    #[test]
    fn test_json_of_names_the_file_and_the_two_declarations_a_callee_matched() {
        let ambiguous = declarations_of(&[
            ("billing", &["src/billing/**"]),
            ("reporting", &["src/**/report*.ts"]),
        ])
        .declared_domain_of(Path::new("/repo/src/billing/report.ts"))
        .expect_err("2 つの宣言に当たる");
        let signals = accidental_duplication()
            .with_callee_domain_overlap(CalleeDomainOverlap::AmbiguousDomain(ambiguous));

        let json = json_of_signals(&signals, Explanation::AskedSignals);

        let value = reason_of(&json, "callee-domain-overlap")["value"].clone();
        assert_eq!(value["status"], "unmeasurable");
        assert_eq!(value["reason"], "ambiguous-domain");
        assert_eq!(value["path"], "/repo/src/billing/report.ts");
        assert_eq!(value["domains"], json!(["billing", "reporting"]));
    }

    /// [`accidental_duplication`] の片側だけが `billing` の宣言に当たった形。
    fn accidental_duplication_with_one_declared_side() -> Signals {
        let declared =
            DeclaredDomains::new(Some(DomainName::new("billing").expect("裸のキー")), None)
                .expect("片側は当たっている");

        accidental_duplication().with_declared_domains(declared)
    }

    #[test]
    fn test_json_of_reports_declared_domains_instead_of_steps() {
        let json = json_of_signals(
            &accidental_duplication_with_one_declared_side(),
            Explanation::AskedSignals,
        );

        let value = reason_of(&json, "module-distance")["value"].clone();
        assert_eq!(value["status"], "measured");
        assert_eq!(value["declared_domain_a"], "billing");
        assert_eq!(value["declared_domain_b"], Value::Null);
        assert!(
            value.get("steps").is_none(),
            "宣言で比べたときは段数を出さない: {value:#}"
        );
    }

    #[test]
    fn test_json_of_with_explain_does_not_report_steps_it_did_not_apply() {
        // 対照は `test_json_of_with_explain_reports_the_steps_it_counted_as_separate`
        // （宣言が無ければ段数を出す）
        let json = json_of_signals(
            &accidental_duplication_with_one_declared_side(),
            Explanation::AllSignals,
        );

        let reason = reason_of(&json, "module-distance");
        assert!(
            reason.get("separate_directory_steps").is_none(),
            "当てていない段数を出さない: {reason:#}"
        );
    }

    /// 葉の綴りの違いだけを差し替えた、構造が似ていて依存先が食い違う組の JSON。
    fn json_of_leaf_divergence(leaf_divergence: LeafDivergence, explanation: Explanation) -> Value {
        let signals = Signals::new(
            StructuralSimilarity::Measured(measured(1.0)),
            leaf_divergence,
            ImportOverlap::Measured(measured(0.0)),
            separate_directories(),
        );

        json_of_signals(&signals, explanation)
    }

    #[test]
    fn test_json_of_divergent_leaves_carries_every_pair() {
        let divergent = DivergentLeaves::new(vec![
            DivergentLeaf::new("hover_provider", "references_provider"),
            DivergentLeaf::new("Hover", "References"),
        ])
        .expect("2 組あるので作れる");

        let json = json_of_leaf_divergence(
            LeafDivergence::Diverged(divergent),
            Explanation::AskedSignals,
        );

        assert_eq!(
            reason_of(&json, "leaf-divergence"),
            json!({
                "signal": "leaf-divergence",
                "value": {
                    "status": "measured",
                    "divergent_leaves": [
                        { "a": "hover_provider", "b": "references_provider" },
                        { "a": "Hover", "b": "References" },
                    ],
                },
                "lean": "toward-do-not-extract",
            })
        );
    }

    #[test]
    fn test_json_of_leaves_without_divergence_carries_an_empty_list() {
        let json = json_of_leaf_divergence(LeafDivergence::NoDivergence, Explanation::AskedSignals);

        assert_eq!(
            reason_of(&json, "leaf-divergence")["value"],
            json!({ "status": "measured", "divergent_leaves": [] })
        );
    }

    #[test]
    fn test_json_of_unaligned_leaves_is_left_out_by_default() {
        // 対照は下のテスト。同じ入力で `--explain` なら出る
        let json =
            json_of_leaf_divergence(LeafDivergence::UnalignedTokens, Explanation::AskedSignals);

        assert!(
            !signal_names_of(&json).contains(&"leaf-divergence"),
            "{json:#}"
        );
    }

    #[test]
    fn test_json_of_unaligned_leaves_is_explained_as_not_asked() {
        let json =
            json_of_leaf_divergence(LeafDivergence::UnalignedTokens, Explanation::AllSignals);

        assert_eq!(
            reason_of(&json, "leaf-divergence")["value"],
            json!({ "status": "not-asked", "reason": "unaligned-tokens" })
        );
    }

    #[test]
    fn test_json_of_leaves_without_tokens_is_unmeasurable_by_default() {
        let json = json_of_leaf_divergence(LeafDivergence::NoTokens, Explanation::AskedSignals);

        assert_eq!(
            reason_of(&json, "leaf-divergence")["value"],
            json!({ "status": "unmeasurable", "reason": "no-tokens" })
        );
    }

    /// `docs/json-output.schema.json` を読んだもの。
    fn schema() -> Value {
        serde_json::from_str(include_str!("../../docs/json-output.schema.json"))
            .expect("スキーマは JSON として読める")
    }

    /// スキーマの `$defs` の 1 つが `properties` に並べたキー。
    fn schema_property_names_of(definition: &str) -> BTreeSet<String> {
        let schema = schema();
        let Some(properties) = schema["$defs"][definition]["properties"].as_object() else {
            panic!("スキーマの $defs.{definition} に properties がある");
        };
        properties.keys().cloned().collect()
    }

    /// スキーマの `$defs` の 1 つが閉じた語彙として並べた綴り（`oneOf` の `const`）。
    fn schema_constants_of(definition: &str) -> BTreeSet<String> {
        let schema = schema();
        let Some(alternatives) = schema["$defs"][definition]["oneOf"].as_array() else {
            panic!("スキーマの $defs.{definition} は oneOf で値を並べる");
        };
        alternatives
            .iter()
            .map(|alternative| {
                alternative["const"]
                    .as_str()
                    .expect("並べた値はどれも文字列の const")
                    .to_owned()
            })
            .collect()
    }

    /// オブジェクトが持つキー。
    fn keys_of(value: &Value) -> BTreeSet<String> {
        value
            .as_object()
            .expect("オブジェクトで出る")
            .keys()
            .cloned()
            .collect()
    }

    /// 出力のキーのうち、スキーマが定義していないもの。空ならスキーマが追いついている。
    fn undefined_keys_of(value: &Value, defined: &BTreeSet<String>) -> BTreeSet<String> {
        keys_of(value).difference(defined).cloned().collect()
    }

    /// 根拠の `value` に出るキーを、スキーマが定義したキーすべてにわたって出す見本。
    ///
    /// 各キーを出す形を 1 つずつ選んである。新しいキーを足したら、それを出す形もここに足す
    /// （足さなければ [`test_schema_defines_exactly_the_keys_of_a_signal_value`] が落ちる）。
    fn sample_values() -> Vec<Value> {
        let divergent =
            DivergentLeaves::new(vec![DivergentLeaf::new("a", "b")]).expect("1 組あるので作れる");
        let declarations = DomainDeclarations::default();
        let callers = |path: &str| {
            CallerDomains::from_reference_paths(&[PathBuf::from(path)], &declarations)
                .expect("宣言は食い違わない")
                .expect("参照元は 1 件")
        };
        let ambiguous = declarations_of(&[
            ("billing", &["src/billing/**"]),
            ("reporting", &["src/**/report*.ts"]),
        ])
        .declared_domain_of(Path::new("/repo/src/billing/report.ts"))
        .expect_err("2 つの宣言に当たる");
        let invalid_position =
            crate::semantics::caller_domain::ReferenceSourceError::InvalidPosition {
                path: PathBuf::from("/repo/src/caller.rs"),
                position: crate::source_position::SourcePosition::from_lsp_position(
                    lsp_types::Position::new(3, 7),
                ),
            };
        let unreadable_import = Signals::new(
            StructuralSimilarity::Measured(measured(0.91)),
            LeafDivergence::UnalignedTokens,
            ImportOverlap::Unavailable(ImportsUnavailable::UnreadableDeclaration { line: line(2) }),
            separate_directories(),
        );
        let signals = [
            accidental_duplication(),
            unreadable_import,
            accidental_duplication_with_one_declared_side(),
            accidental_duplication().with_semantics(
                TypeSignatureMatch::Unifiable,
                CallerDomainOverlap::Measured(MeasuredCallerDomains::new(
                    callers("/repo/src/billing/invoice.ts"),
                    callers("/repo/src/inventory/stock.ts"),
                )),
            ),
            accidental_duplication().with_semantics(
                TypeSignatureMatch::OverloadSetMiscounted {
                    counted: overload_count(3),
                    found: 1,
                },
                CallerDomainOverlap::ProjectUnrooted {
                    markers: vec!["tsconfig.json".to_owned()],
                },
            ),
            accidental_duplication()
                .with_semantics(
                    TypeSignatureMatch::UnopenedTypeName {
                        reason: UnopenedReason::CyclicAlias,
                    },
                    CallerDomainOverlap::UnclassifiedReference(invalid_position),
                )
                .with_callee_domain_overlap(CalleeDomainOverlap::AmbiguousDomain(ambiguous)),
            accidental_duplication()
                .with_semantics(
                    TypeSignatureMatch::UntracedTypeName {
                        reason: UntracedReason::OmittedTypeAnnotation,
                    },
                    CallerDomainOverlap::NoReferences,
                )
                .with_callee_domain_overlap(CalleeDomainOverlap::SeveralCallHierarchyItems {
                    count: 2,
                }),
        ];
        let mut outputs: Vec<Value> = signals
            .iter()
            .map(|signals| json_of_signals(signals, Explanation::AllSignals))
            .collect();
        outputs.push(json_of_callees_in_separate_domains(Explanation::AllSignals));
        outputs.push(json_of_leaf_divergence(
            LeafDivergence::Diverged(divergent),
            Explanation::AllSignals,
        ));

        outputs
            .iter()
            .flat_map(|output| {
                output["reasons"]
                    .as_array()
                    .expect("根拠は配列で出る")
                    .iter()
                    .map(|reason| reason["value"].clone())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn test_json_of_carries_the_schema_version_at_the_top() {
        let json = json_of_signals(&accidental_duplication(), Explanation::AskedSignals);

        assert_eq!(json["schema_version"], JSON_SCHEMA_VERSION);
    }

    #[test]
    fn test_scan_json_of_carries_the_schema_version_once_for_the_whole_walk() {
        // 走査の中では最上位の 1 つが版を決め、中のペアには付けない
        let json = scan_json_of_fixture("scan");

        assert_eq!(json["schema_version"], JSON_SCHEMA_VERSION);
        assert!(
            json["candidate_pairs"][0].get("schema_version").is_none(),
            "走査の中のペアに同じ版を並べない: {:#}",
            json["candidate_pairs"][0]
        );
    }

    #[test]
    fn test_schema_declares_the_version_the_output_carries() {
        assert_eq!(
            schema()["$defs"]["schema_version"]["const"],
            JSON_SCHEMA_VERSION
        );
    }

    #[test]
    fn test_schema_lists_exactly_the_verdicts_the_classification_returns() {
        // `_` を置かない match。バリアントを足すとここがコンパイルで落ち、下の並びの直し忘れを止める
        match Verdict::Review {
            Verdict::ExtractCandidate | Verdict::DoNotExtract | Verdict::Review => {}
        }
        let verdicts: BTreeSet<String> = [
            Verdict::ExtractCandidate,
            Verdict::DoNotExtract,
            Verdict::Review,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();

        assert_eq!(schema_constants_of("verdict"), verdicts);
    }

    #[test]
    fn test_schema_lists_exactly_the_leans_the_output_names() {
        // verdict と同じく、バリアントを足すとコンパイルで落ちる
        match Lean::Neither {
            Lean::TowardExtract | Lean::TowardDoNotExtract | Lean::Neither => {}
        }
        let leans: BTreeSet<String> =
            [Lean::TowardExtract, Lean::TowardDoNotExtract, Lean::Neither]
                .into_iter()
                .map(|lean| lean_name_of(lean).to_owned())
                .collect();

        assert_eq!(schema_constants_of("lean"), leans);
    }

    #[test]
    fn test_schema_lists_exactly_the_signal_statuses_the_output_names() {
        let statuses: BTreeSet<String> = [MEASURED_STATUS, UNMEASURABLE_STATUS, NOT_ASKED_STATUS]
            .into_iter()
            .map(str::to_owned)
            .collect();

        assert_eq!(schema_constants_of("status"), statuses);
    }

    #[test]
    fn test_schema_defines_exactly_the_keys_of_a_compare_output() {
        // 両方向で比べる。実装だけが持つキーはスキーマが古く、スキーマだけが持つキーは
        // 実装が消した（読む側が壊れる）か改名した
        let json = json_of_signals(&accidental_duplication(), Explanation::AllSignals);
        let defined: BTreeSet<String> = schema_property_names_of("pair")
            .union(&schema_property_names_of("compare_output"))
            .cloned()
            .collect();

        assert_eq!(keys_of(&json), defined);
        assert_eq!(
            keys_of(&json["location_a"]),
            schema_property_names_of("location")
        );
    }

    #[test]
    fn test_schema_defines_exactly_the_keys_of_a_reason_with_every_applied_threshold() {
        // 構造類似度は threshold を、ディレクトリで比べたモジュール距離は
        // separate_directory_steps を `--explain` で持つ。2 つを合わせると reason の全キーになる
        let json = json_of_signals(&accidental_duplication(), Explanation::AllSignals);
        let keys: BTreeSet<String> = ["structural-similarity", "module-distance"]
            .into_iter()
            .flat_map(|signal| keys_of(&reason_of(&json, signal)))
            .collect();

        assert_eq!(keys, schema_property_names_of("reason"));
    }

    #[test]
    fn test_schema_defines_every_key_of_a_domain_count_and_a_divergent_leaf() {
        let callees = json_of_callees_in_separate_domains(Explanation::AskedSignals);
        let divergent =
            DivergentLeaves::new(vec![DivergentLeaf::new("a", "b")]).expect("1 組あるので作れる");
        let leaves = json_of_leaf_divergence(
            LeafDivergence::Diverged(divergent),
            Explanation::AskedSignals,
        );

        assert_eq!(
            undefined_keys_of(
                &reason_of(&callees, "callee-domain-overlap")["value"]["callees_a"][0],
                &schema_property_names_of("domain_count")
            ),
            BTreeSet::new()
        );
        assert_eq!(
            keys_of(&reason_of(&leaves, "leaf-divergence")["value"]["divergent_leaves"][0]),
            schema_property_names_of("divergent_leaf")
        );
    }

    #[test]
    fn test_schema_refers_only_to_definitions_it_has() {
        let schema = schema();
        let text = schema.to_string();
        let referred: BTreeSet<&str> = text
            .split("\"$ref\":\"#/$defs/")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let defined: BTreeSet<&str> = schema["$defs"]
            .as_object()
            .expect("$defs はオブジェクト")
            .keys()
            .map(String::as_str)
            .collect();

        assert!(!referred.is_empty(), "$ref を 1 つ以上たどれている");
        assert_eq!(
            referred.difference(&defined).collect::<Vec<_>>(),
            Vec::<&&str>::new()
        );
    }

    #[test]
    fn test_schema_defines_exactly_the_keys_of_a_scan_output() {
        let json = scan_json_of_fixture("scan-skipped");

        assert_eq!(keys_of(&json), schema_property_names_of("scan_output"));
        assert_eq!(
            keys_of(&json["unchunkable"][0]),
            schema_property_names_of("location")
        );
        assert_eq!(
            undefined_keys_of(&json["walked"], &schema_property_names_of("walked")),
            BTreeSet::new()
        );
        assert_eq!(
            undefined_keys_of(
                &json["skipped_files"][0],
                &schema_property_names_of("skipped_file")
            ),
            BTreeSet::new()
        );
    }

    #[test]
    fn test_schema_defines_exactly_the_keys_of_a_signal_value() {
        // 見本すべての value のキーを合わせたものと、スキーマの value のキーを両方向で比べる
        let keys: BTreeSet<String> = sample_values().iter().flat_map(keys_of).collect();

        assert_eq!(keys, schema_property_names_of("value"));
    }
}
