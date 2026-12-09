//! 構文だけを見る層（計画の Stage 1: 候補抽出）。
//!
//! チャンク化・AST 正規化・類似度・import 収集を担う。**LSP を知らない**ので、
//! サーバが入っていない環境でもここまでは動く（`rules/architecture.md`「依存方向のルール」）。
//!
//! 意味情報を見る層は `semantics`、判定は `classification` が持つ。
//! **このツールの主張（構文が似ていることと意味が同じことは別物）が、
//! そのままモジュールの分かれ目になっている。**
//!
//! チャンクの範囲と import の指定子は tree-sitter の構文木から採る（`tree`）。
//! **どのノードがチャンク / import かという語彙は `chunk` と `import` が持ち**、
//! 木を歩く手順だけを `tree` に置く。
//!
//! 構造類似度は構文木を正規化したトークン列の重なりで出す（`token`）。
//! 正規化の粒度もそこが持つ。正規化で捨てた葉の綴りを、列が揃う 2 つのチャンクの
//! 同じ位置どうしで突き合わせるのは `leaf_divergence`。
//!
//! シグネチャに書かれた型名とその位置は `type_reference` が集める。**その名前が何を
//! 指しているかは尋ねない**（尋ねるのは `semantics`）。ここが決めるのは、どこを指して
//! 尋ねればよいかまで。
//!
//! 型 1 つ分の綴りの中で型名がどこに書かれているかは `type_spelling` が構文木から決める。
//! **何に差し替えるかは知らない**ので、ここも LSP を知らないまま保たれる。
//!
//! 同じ綴りを型の構造として読むのは `type_structure`。**書かれ方の違い（括弧・引数名・
//! タプルのラベル・共用体の並び）を落とすのが目的**で、単一化の可否を比べるのは
//! それを受け取る `semantics::type_signature` の側。
//!
//! Rust の関数の綴りは `rust_callable` が読む。**文法が別なので `type_structure` とは分ける**
//! （境界・ライフタイムの書き分けを落とすのが目的なのは同じ）。Swift は `swift_callable`、
//! Java は `java_callable` が読む。

pub mod chunk;
pub mod import;
pub(crate) mod java_callable;
pub(crate) mod java_qualified_name;
pub mod leaf_divergence;
pub mod line_range;
pub mod module_distance;
pub(crate) mod rust_callable;
pub(crate) mod rust_test_scope;
pub(crate) mod swift_callable;
pub(crate) mod swift_package;
pub(crate) mod swift_test_source;
pub mod token;
pub mod tree;
pub mod type_reference;
pub(crate) mod type_spelling;
pub(crate) mod type_structure;
