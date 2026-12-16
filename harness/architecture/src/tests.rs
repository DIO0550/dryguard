use super::*;

#[test]
fn permitted_edges_only_lead_to_earlier_layers() {
    for (index, (layer, targets)) in LAYERS.iter().enumerate() {
        for target in *targets {
            assert!(
                LAYERS[..index].iter().any(|(name, _)| name == target),
                "{layer} -> {target}"
            );
        }
    }
}

#[test]
fn forbidden_dependencies_report_both_layers_and_location() {
    for (file, text, edge) in [
        (
            "syntax.rs",
            "use crate::semantics::S as Alias;",
            "syntax -> semantics",
        ),
        (
            "syntax/tree.rs",
            "use crate::{location::L, classification::{A, B}};",
            "syntax -> classification",
        ),
        (
            "syntax/tree.rs",
            "use super::super::domain_declaration;",
            "syntax -> domain_declaration",
        ),
        (
            "classification.rs",
            "mod inner { use super::{super::lsp}; }",
            "classification -> lsp",
        ),
        (
            "classification.rs",
            "fn f(x: crate::r#config::X) {}",
            "classification -> config",
        ),
        (
            "semantics.rs",
            "fn f(){ crate /* gap */ :: pipeline::run(); }",
            "semantics -> pipeline",
        ),
        (
            "lsp.rs",
            "fn f(){dbg!(crate::pipeline::run());}",
            "lsp -> pipeline",
        ),
        (
            "syntax.rs",
            "macro_rules! m {() => {$crate::semantics::f()};}",
            "syntax -> semantics",
        ),
        ("threshold.rs", "use crate::syntax;", "threshold -> syntax"),
    ] {
        let error = check_source(Path::new(file), text).unwrap_err().to_string();
        assert!(error.contains(edge) && error.contains(":1:"), "{error}");
    }
}

#[test]
fn macro_import_groups_check_each_branch_from_the_same_root() {
    let path = Path::new("syntax.rs");
    let source = "macro_rules! imports { () => { pub use crate::{location::Item, syntax::T}; } }";
    check_source(path, source).unwrap();
    let mixed = source.replace("syntax::T", "semantics::T");
    let error = check_source(path, &mixed).unwrap_err().to_string();
    assert!(error.contains("syntax -> semantics"), "{error}");
}

#[test]
fn root_aliases_and_globs_cannot_hide_the_target() {
    for source in [
        "use crate as root;",
        "use crate::*;",
        "use super::*;",
        "use crate::{self as root};",
        "extern crate self as root;",
    ] {
        assert!(
            check_source(Path::new("syntax.rs"), source).is_err(),
            "{source}"
        );
    }
}

#[test]
fn comments_literals_local_and_downward_paths_are_allowed() {
    let text = r##"
        //! crate::pipeline
        /* use crate::lsp::Client; */
        use crate::{location::Location, syntax::chunk::Chunk};
        const A: &str = r#"crate::semantics"#;
        mod tests { use super::*; use crate::test_support::line; }
    "##;
    check_source(Path::new("syntax.rs"), text).unwrap();
    check_source(Path::new("syntax/chunk.rs"), "use super::tree::Grammar;").unwrap();
    check_source(Path::new("pipeline.rs"), "use crate::semantics::S;").unwrap();
}

#[test]
fn unknown_layers_require_a_decision() {
    assert!(check_source(Path::new("another.rs"), "pub fn f() {}").is_err());
    assert!(check_source(Path::new("lib.rs"), "pub mod another;").is_err());
}
