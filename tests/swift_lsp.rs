//! 実際の sourcekit-lsp で hover / references / callHierarchy を確かめる。
//!
//! サーバを要するので通常の `cargo test` では飛ばし、CI で `--ignored` を実行する。

use std::path::PathBuf;
use std::time::Instant;

use dryguard::classification::ConfiguredThresholds;
use dryguard::classification::signal::TypeSignatureMatch;
use dryguard::codebase::source_of;
use dryguard::domain_declaration::DomainDeclarations;
use dryguard::line_number::LineNumber;
use dryguard::location::Location;
use dryguard::lsp::{
    CalleesOutcome, Client, DeclarationSiteOutcome, HoverOutcome, ReferencesOutcome, ServerCommand,
    SourceDocument, WorkspaceRoot,
};
use dryguard::pipeline::{chunk_pair_of, measured_pair_of};
use dryguard::semantics::caller_domain::{
    CallerDomains, CallerDomainsOutcome, ReferenceSources, caller_domains_outcome_of,
};
use dryguard::semantics::resolved_type::UnopenedReason;
use dryguard::source_position::SourcePosition;
use dryguard::threshold::Threshold;

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_answers_both_candidates_in_one_session() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift-lsp");
    let path = fixture.join("Sources/Shop/Total.swift");
    let caller = fixture.join("Sources/Shop/Checkout.swift");
    // sourcekit-lsp は根の Package.swift からビルド設定を組む。開くファイルのディレクトリを渡すと
    // index が作られず、別ファイルの参照元が返らない（`pipeline` も印のディレクトリを根にする）
    let root = WorkspaceRoot::enclosing(&[path.clone(), fixture.join("Package.swift")])
        .expect("Package.swift を含む根");
    let document = SourceDocument::new(&path, source_of(&path).expect("フィクスチャを読める"))
        .expect("ドキュメントを作れる");

    let started = Instant::now();
    let client = Client::start(&ServerCommand::swift()).expect("sourcekit-lsp を起動できる");
    let mut session = client.handshake(&root).expect("握手できる");
    let handshake = started.elapsed();
    session.open_document(&document).expect("ファイルを開ける");

    for (line, signature) in [
        (4, "func total(items: [Int], discount: Double = 0.1) -> Int"),
        (9, "func subtotal(items: [Int], rate: Double = 0.2) -> Int"),
    ] {
        let position = SourcePosition::from_preceding_text(
            LineNumber::new(line).expect("正の行番号"),
            "func ",
        );
        let hover = session
            .hover(&document, position)
            .expect("hover を尋ねられる");
        // 宣言に書かれたとおりの綴り（既定値を含む）を先頭のフェンスに置き、doc コメントはフェンスの外に続ける
        assert!(
            matches!(hover, HoverOutcome::Answered(ref text) if text.as_str() == signature),
            "{signature}: {hover:?}"
        );

        // swift build を走らせていなくても、background indexing が終われば別ファイルの参照元が返る
        let references = session
            .references(&document, position)
            .expect("references を尋ねられる");
        let ReferencesOutcome::Answered(references) = references else {
            panic!("{signature} の参照元が返る: {references:?}");
        };
        assert!(
            references
                .iter()
                .any(|reference| reference.path() == caller),
            "{signature} の呼び出し元: {references:?}"
        );

        let callees = session
            .callees(&document, position)
            .expect("callHierarchy を尋ねられる");
        assert!(
            matches!(callees, CalleesOutcome::Answered(ref paths) if !paths.is_empty()),
            "{signature} の呼び出し先: {callees:?}"
        );
    }

    let queried = started.elapsed();
    session.shutdown().expect("正常終了できる");
    // 握手の時間は index を作り終えるまでの待ちを含む
    eprintln!(
        "sourcekit-lsp: handshake+index={handshake:?}, hover/references/callHierarchy x2={:?}, shutdown={:?}, total={:?}",
        queried - handshake,
        started.elapsed() - queried,
        started.elapsed()
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_references_from_swift_test_target_helpers_are_not_counted() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/swift-package-test-references");
    let path = fixture.join("Sources/Shop/Checkout.swift");
    let commands = fixture.join("Tests/ShopTests/Commands.swift");
    let root = WorkspaceRoot::enclosing(&[path.clone(), fixture.join("Package.swift")])
        .expect("Package.swift を含む根");
    let document = SourceDocument::new(&path, source_of(&path).expect("フィクスチャを読める"))
        .expect("ドキュメントを作れる");
    let position = SourcePosition::from_preceding_text(
        LineNumber::new(1).expect("正の行番号"),
        "public func ",
    );

    let client = Client::start(&ServerCommand::swift()).expect("sourcekit-lsp を起動できる");
    let mut session = client.handshake(&root).expect("握手できる");
    session.open_document(&document).expect("ファイルを開ける");

    let references = session
        .references(&document, position)
        .expect("参照元を尋ねられる");
    let ReferencesOutcome::Answered(references) = references else {
        panic!("checkout の参照元が返る: {references:?}");
    };
    assert!(
        references
            .iter()
            .any(|reference| reference.path() == commands),
        "補助ファイルもサーバの応答に含まれる: {references:?}"
    );

    let declarations = DomainDeclarations::default();
    let expected = CallerDomains::from_reference_paths(&[path], &declarations)
        .expect("宣言がない")
        .expect("本番参照がある");
    let outcome = caller_domains_outcome_of(
        &mut session,
        &document,
        position,
        &declarations,
        &mut ReferenceSources::default(),
    )
    .expect("参照元ドメインを数えられる");
    assert_eq!(outcome, CallerDomainsOutcome::Counted(expected));
    session.shutdown().expect("正常終了できる");
}

/// `tests/fixtures/swift-lsp` の指定ファイルで、`function` を宣言している行の位置。
fn signature_fixture(file: &str, function: &str) -> Location {
    declaration_fixture(file, &format!("func {function}("))
}

fn declaration_fixture(file: &str, declaration: &str) -> Location {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/swift-lsp/Sources/Shop")
        .join(file);
    let Ok(source) = source_of(&path) else {
        panic!("フィクスチャを読める: {}", path.display());
    };
    let Some(line) = source.lines().position(|line| line.contains(declaration)) else {
        panic!("フィクスチャにその宣言がある: {declaration}");
    };

    let text = format!("{}:{}", path.display(), line + 1);
    let Ok(location) = text.parse() else {
        panic!("組み立てた位置は解釈できる: {text}");
    };
    location
}

/// 2 つの関数を `compare` の経路で比べた、型シグネチャのシグナル。
///
/// **構造類似度の閾値を 0 にして必ず尋ねる**（`tests/rust_lsp.rs` と同じ理由）。
fn type_signature_match_of(function_a: &str, function_b: &str) -> TypeSignatureMatch {
    measured_type_signature_match_of(
        &signature_fixture("Signatures.swift", function_a),
        &signature_fixture("Signatures.swift", function_b),
    )
}

fn measured_type_signature_match_of(a: &Location, b: &Location) -> TypeSignatureMatch {
    let Ok(pair) = chunk_pair_of(a, b) else {
        panic!("どちらも関数の中を指している");
    };
    let Some(every_pair) = Threshold::new(0.0) else {
        panic!("0.0 は閾値にできる");
    };
    let thresholds = ConfiguredThresholds::default().with_structural_similarity(every_pair);

    let Ok(measured) = measured_pair_of(
        &pair,
        thresholds,
        &DomainDeclarations::default(),
        &ServerCommand::swift(),
    ) else {
        panic!("宣言が無ければ食い違わない");
    };
    if let Some(error) = measured.semantics_error() {
        panic!("実サーバには尋ねられる: {error}");
    }

    measured.signals().type_signature_match()
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_functions_of_the_same_type_are_unifiable() {
    // 関数名と本体だけが違う。`Int` は両側とも標準ライブラリの同じ宣言へ辿る
    assert_eq!(
        type_signature_match_of("doubled", "tripled"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_functions_differing_only_in_labels_are_not_unifiable() {
    // `doubled(value: 1)` と `scaled(by: 1)`。内部名は同じ `value`
    assert_eq!(
        type_signature_match_of("doubled", "scaled"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_functions_taking_different_types_are_not_unifiable() {
    assert_eq!(
        type_signature_match_of("doubled", "halved"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_optional_sugar_and_named_optional_are_unifiable() {
    // hover は `Int?` と `Optional<Int>` を書かれたとおりに綴る。`Optional` が標準ライブラリを
    // 指すと辿れたときだけ、省略形と重ねる
    assert_eq!(
        type_signature_match_of("unwrapped", "defaulted"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_extension_initializers_compare_the_receivers_constraints_across_files() {
    // Value の宣言は Selection.swift にあり、拡張側では where の左辺だけに現れる。
    let array = declaration_fixture("Selection+Init.swift", "init<T>(items:");
    let optional = declaration_fixture("Selection+Init.swift", "init<U>(items:");
    assert_eq!(
        measured_type_signature_match_of(&array, &optional),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_members_of_extensions_with_different_constraints_are_not_unifiable() {
    // hover はどちらも `func …(by scale: Int) -> Int` で、`where` を綴らない
    assert_eq!(
        type_signature_match_of("summed", "weighted"),
        TypeSignatureMatch::NotUnifiable
    );
    // `Element == [Int]` は型名（`Array` / `Int`）が揃うので、制約の形だけで分かれる
    assert_eq!(
        type_signature_match_of("summed", "flattened"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_members_of_extensions_with_the_same_constraint_are_unifiable() {
    // 別々の `extension Array where Element == Int` に書いた、ラベルと型が同じメソッド
    assert_eq!(
        type_signature_match_of("summed", "totalled"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_members_of_bound_extensions_with_and_without_sugar_are_unifiable() {
    // `extension Array<Int>` と `extension [Int]`。`Array` が標準ライブラリを指すと辿れるので重なる
    assert_eq!(
        type_signature_match_of("counted", "sugared"),
        TypeSignatureMatch::Unifiable
    );
    // 対照: 型引数が違えば重ならない
    assert_eq!(
        type_signature_match_of("counted", "measured"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_definition_of_standard_types_points_at_a_swift_interface() {
    // 標準ライブラリを宣言の場所で見分ける前提（`semantics::resolved_type` の
    // `is_swift_standard_library_site`）を、実サーバの答えで確かめる
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift-lsp");
    let path = fixture.join("Sources/Shop/Signatures.swift");
    let root = WorkspaceRoot::enclosing(&[path.clone(), fixture.join("Package.swift")])
        .expect("Package.swift を含む根");
    let source = source_of(&path).expect("フィクスチャを読める");
    let document = SourceDocument::new(&path, source.clone()).expect("ドキュメントを作れる");

    let client = Client::start(&ServerCommand::swift()).expect("sourcekit-lsp を起動できる");
    let mut session = client.handshake(&root).expect("握手できる");
    session.open_document(&document).expect("ファイルを開ける");

    let line_of = |text: &str| {
        source
            .lines()
            .position(|line| line.contains(text))
            .expect("フィクスチャにその行がある")
    };
    for (line_text, preceding) in [
        ("func doubled(", "func doubled(value: "),
        ("func defaulted(", "func defaulted(value: "),
    ] {
        let position = SourcePosition::from_preceding_text(
            LineNumber::from_index(line_of(line_text)),
            preceding,
        );
        let definition = session
            .definition(&document, position)
            .expect("definition を尋ねられる");
        let hover = session
            .hover(&document, position)
            .expect("hover を尋ねられる");
        eprintln!("sourcekit-lsp: {preceding}: definition={definition:?} hover={hover:?}");
        let DeclarationSiteOutcome::Answered(site) = definition else {
            panic!("{preceding}: 標準ライブラリの宣言の場所が返る: {definition:?} / {hover:?}");
        };
        let shown = site.path().display().to_string();
        assert!(
            shown.ends_with(".swiftinterface") && shown.contains("Swift"),
            "{preceding}: {shown} / {hover:?}"
        );
    }

    session.shutdown().expect("正常終了できる");
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_function_through_a_typealias_and_its_right_side_are_unifiable() {
    // `charged(value: Money)` と `doubled(value: Int)`。`Money` は別ファイルの `typealias Money = Int`
    assert_eq!(
        type_signature_match_of("charged", "doubled"),
        TypeSignatureMatch::Unifiable
    );
    // 対照: 右辺と別の型とは重ならない
    assert_eq!(
        type_signature_match_of("charged", "halved"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_typealias_with_modifiers_is_opened() {
    // hover は `public typealias Cost = Double` と修飾子ごと綴る
    assert_eq!(
        type_signature_match_of("costed", "halved"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_chained_typealias_is_opened_to_the_end() {
    // `Fee = Money`、`Money = Int`。右辺の `Money` は宣言側のファイルの位置から辿る
    assert_eq!(
        type_signature_match_of("feed", "doubled"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_generic_typealias_applied_to_type_arguments_and_its_right_side_are_unifiable()
{
    // `coupled(value: Couple<Int>)` と `paired(value: (Int, Int))`。`Couple<T>` は別ファイルの
    // `typealias Couple<T> = (T, T)` で、使用側の `Int` を右辺の `T` へ当てはめる
    assert_eq!(
        type_signature_match_of("coupled", "paired"),
        TypeSignatureMatch::Unifiable
    );
    // 対照: 当てはめた型引数と違う右辺とは重ならない
    assert_eq!(
        type_signature_match_of("coupled", "mixed"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_typealias_that_may_name_type_variables_is_not_opened() {
    // 型引数を持つ型の中の `typealias Item = T`。開くと `Box<Int>.Item` と `Box<String>.Item` が重なる
    assert_eq!(
        type_signature_match_of("boxed", "doubled"),
        TypeSignatureMatch::UnopenedTypeName {
            reason: UnopenedReason::UnopenableAlias
        }
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_typealias_in_a_generated_interface_and_its_right_side_are_unifiable() {
    // `waited(value: TimeInterval)` と `halved(value: Double)`。`TimeInterval` は Foundation の
    // 生成インタフェースの `public typealias TimeInterval = Double`。右辺の `Double` は
    // 生成インタフェースの位置から辿る
    assert_eq!(
        type_signature_match_of("waited", "halved"),
        TypeSignatureMatch::Unifiable
    );
    // 対照: 右辺と別の型とは重ならない
    assert_eq!(
        type_signature_match_of("waited", "doubled"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_standard_library_composition_typealias_and_its_right_side_are_unifiable() {
    // `Codable` は標準ライブラリの `public typealias Codable = Decodable & Encodable`
    assert_eq!(
        type_signature_match_of("coded", "composed"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_standard_library_any_object_is_compared_by_its_declaration_site() {
    // `AnyObject` は標準ライブラリの生成インタフェースに `public typealias AnyObject` と
    // 右辺（`Builtin::AnyObject`）を綴らずに置かれる。利用者は右辺を書けないので、宣言の場所で比べる
    assert_eq!(
        type_signature_match_of("objected", "doubled"),
        TypeSignatureMatch::NotUnifiable
    );
    // 右辺に `AnyObject` を書いたエイリアスも、同じ宣言に着く
    assert_eq!(
        type_signature_match_of("objected", "sharedObject"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_protocols_spelled_with_and_without_any_are_unifiable() {
    // `any` を付けない `P` と `any P` は同じ existential を指す
    for (bare, spelled_with_any) in [
        ("objected", "existentialObject"),
        ("described", "existentialDescribed"),
        ("sendableObject", "existentialSendableObject"),
    ] {
        assert_eq!(
            type_signature_match_of(bare, spelled_with_any),
            TypeSignatureMatch::Unifiable,
            "{bare} / {spelled_with_any}"
        );
    }
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_standard_library_types_qualified_with_the_module_are_unifiable() {
    assert_eq!(
        type_signature_match_of("objected", "qualifiedObject"),
        TypeSignatureMatch::Unifiable
    );
    assert_eq!(
        type_signature_match_of("qualifiedInt", "doubled"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_types_qualified_with_another_module_are_unifiable() {
    // `Foundation.Date` の宣言は再輸出元の FoundationEssentials にあり、前の区切りのモジュール名と一致しない
    assert_eq!(
        type_signature_match_of("qualifiedDate", "dated"),
        TypeSignatureMatch::Unifiable
    );
    assert_eq!(
        type_signature_match_of("qualifiedLedger", "ledgered"),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_nested_types_qualified_with_the_module_keep_the_enclosing_type() {
    // `Shop.Ledger.Entry` と `Ledger.Entry` は同じ型だが、`Entry` は `Ledger` の中の宣言なので
    // 前の区切りを落とさず、綴りの違いで重ならない（偽陰性）。直下と取り違えると Unifiable に反転する
    assert_eq!(
        type_signature_match_of("qualifiedEntry", "entried"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_any_object_is_unifiable_across_documents() {
    // sourcekit-lsp は尋ねたドキュメントごとに生成インタフェースの置き場所を変える
    let first = signature_fixture("Signatures.swift", "objected");
    let second = signature_fixture("BinaryTypes.swift", "retained");
    assert_eq!(
        measured_type_signature_match_of(&first, &second),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_redeclared_any_object_is_opened_to_its_own_right_side() {
    // `LocalObjects.AnyObject` は `Int` の別名。名前だけで標準ライブラリの `AnyObject` と見なさない
    assert_eq!(
        type_signature_match_of("localObject", "doubled"),
        TypeSignatureMatch::Unifiable
    );
    assert_eq!(
        type_signature_match_of("localObject", "objected"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_generated_interface_typealias_hiding_a_nameable_type_is_not_opened() {
    // `NSRange` も右辺を綴らずに置かれるが、右辺の `_NSRange` は利用者が直接書ける。
    // 宣言の場所で比べると、同じ型の 2 つを重ならないと答える
    assert_eq!(
        type_signature_match_of("ranged", "doubled"),
        TypeSignatureMatch::UnopenedTypeName {
            reason: UnopenedReason::UnopenableAlias
        }
    );
    // 標準ライブラリの中でも同じ。`PlaygroundQuickLook` の右辺は `_PlaygroundQuickLook`
    assert_eq!(
        type_signature_match_of("quickLooked", "doubled"),
        TypeSignatureMatch::UnopenedTypeName {
            reason: UnopenedReason::UnopenableAlias
        }
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_metatype_alias_matches_its_right_side() {
    assert_eq!(
        type_signature_match_of("aliasedMetatype", "writtenMetatype"),
        TypeSignatureMatch::Unifiable
    );
    assert_eq!(
        type_signature_match_of("writtenMetatype", "doubled"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_nested_protocol_metatypes_distinguish_the_scope_of_any() {
    assert_eq!(
        type_signature_match_of("legacyNestedMetatype", "explicitNestedMetatype"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_any_class_matches_the_metatype_of_any_object() {
    // AnyClass の右辺 `any AnyObject.Type` は、基底型の AnyObject まで辿る。
    assert_eq!(
        type_signature_match_of("classMetatype", "objectMetatype"),
        TypeSignatureMatch::Unifiable
    );
    // 対照: `(any AnyObject).Type` は `AnyObject.Protocol` で、別の型
    assert_eq!(
        type_signature_match_of("classMetatype", "objectProtocolMetatype"),
        TypeSignatureMatch::NotUnifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_binary_type_signatures_are_unifiable_across_documents() {
    let first = signature_fixture("Signatures.swift", "firstProcess");
    let second = signature_fixture("BinaryTypes.swift", "secondProcess");
    assert_eq!(
        measured_type_signature_match_of(&first, &second),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_alias_to_a_binary_type_matches_a_direct_use_in_another_document() {
    // Date と Process は別インタフェースを指す。Process も右辺と直接参照で同じ識別子になる。
    let direct = signature_fixture("Signatures.swift", "firstProcess");
    let alias = signature_fixture("BinaryTypes.swift", "aliasedProcess");
    assert_eq!(
        measured_type_signature_match_of(&direct, &alias),
        TypeSignatureMatch::Unifiable
    );
}

#[test]
#[ignore = "sourcekit-lsp が要る。CI では入れて --ignored で走らせる"]
fn test_sourcekit_lsp_different_binary_types_are_not_unifiable_across_documents() {
    let process = signature_fixture("Signatures.swift", "firstProcess");
    let pipe = signature_fixture("BinaryTypes.swift", "processPipe");
    assert_eq!(
        measured_type_signature_match_of(&process, &pipe),
        TypeSignatureMatch::NotUnifiable
    );
}
