//! dryguard の src/ 直下のモジュール間で許す直接参照。先にある層だけを参照できる。
use std::fs;
use std::io;
use std::path::Path;
use tree_sitter::{Node, Parser};

const LAYERS: &[(&str, &[&str])] = &[
    ("line_number", &[]),
    ("threshold", &[]),
    ("domain_declaration", &[]),
    ("location", &["line_number"]),
    ("source_position", &["line_number"]),
    ("similarity", &["threshold"]),
    (
        "syntax",
        &["line_number", "location", "similarity", "source_position"],
    ),
    ("codebase", &["line_number", "syntax"]),
    ("lsp", &["source_position", "syntax", "codebase"]),
    (
        "semantics",
        &[
            "codebase",
            "domain_declaration",
            "line_number",
            "lsp",
            "similarity",
            "source_position",
            "syntax",
        ],
    ),
    (
        "classification",
        &[
            "domain_declaration",
            "semantics",
            "similarity",
            "syntax",
            "threshold",
        ],
    ),
    (
        "config",
        &[
            "classification",
            "domain_declaration",
            "line_number",
            "location",
            "threshold",
        ],
    ),
    (
        "cli",
        &["classification", "codebase", "location", "threshold"],
    ),
    (
        "pipeline",
        &[
            "classification",
            "codebase",
            "domain_declaration",
            "line_number",
            "location",
            "lsp",
            "semantics",
            "similarity",
            "source_position",
            "syntax",
            "threshold",
        ],
    ),
    (
        "report",
        &[
            "classification",
            "domain_declaration",
            "line_number",
            "location",
            "pipeline",
            "semantics",
            "similarity",
            "source_position",
            "syntax",
            "threshold",
        ],
    ),
];

pub fn check_directory(directory: &Path) -> io::Result<()> {
    fn walk(root: &Path, dir: &Path) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                walk(root, &path)?;
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let relative = path.strip_prefix(root).map_err(io::Error::other)?;
                check_source(relative, &fs::read_to_string(&path)?)?;
            }
        }
        Ok(())
    }
    walk(directory, directory)
}

fn known(name: &str) -> bool {
    name == "test_support" || LAYERS.iter().any(|(layer, _)| *layer == name)
}

/// path は src/ からの相対パス。編集前の候補と index にも同じ検査を使う。
pub fn check_source(path: &Path, source: &str) -> io::Result<()> {
    let layer = path
        .iter()
        .next()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let layer = layer.strip_suffix(".rs").unwrap_or(layer);
    if matches!(layer, "main" | "test_support") {
        return Ok(());
    }
    if layer != "lib" && !known(layer) {
        return Err(io::Error::other(format!(
            "src/{}: 未登録のモジュール {layer}",
            path.display()
        )));
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .map_err(io::Error::other)?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| io::Error::other("Rust の解析が中断された"))?;
    let depth = path.iter().count() - usize::from(path.ends_with("mod.rs") || layer == "lib");
    let context = Context {
        path,
        source,
        layer,
    };
    context.visit(tree.root_node(), depth)
}

struct Context<'a> {
    path: &'a Path,
    source: &'a str,
    layer: &'a str,
}

impl<'a> Context<'a> {
    fn text(&self, node: Node<'_>) -> &'a str {
        self.source[node.byte_range()].trim_start_matches("r#")
    }

    fn violation(&self, node: Node<'_>, target: &str) -> io::Error {
        let pos = node.start_position();
        io::Error::other(format!(
            "src/{}:{}:{}: 禁止された依存 {} -> {} (rules/architecture.md)",
            self.path.display(),
            pos.row + 1,
            pos.column + 1,
            self.layer,
            target
        ))
    }

    fn visit(&self, node: Node<'_>, depth: usize) -> io::Result<()> {
        match node.kind() {
            "line_comment" | "block_comment" | "string_literal" | "raw_string_literal"
            | "char_literal" => return Ok(()),
            "mod_item" if depth == 0 => {
                if let Some(name) = node.child_by_field_name("name") {
                    if !known(self.text(name)) {
                        return Err(self.violation(name, self.text(name)));
                    }
                    if let Some(body) = node.child_by_field_name("body") {
                        return Context {
                            layer: self.text(name),
                            ..*self
                        }
                        .visit(body, 1);
                    }
                }
                return Ok(());
            }
            "extern_crate_declaration"
                if node
                    .child_by_field_name("name")
                    .is_some_and(|name| self.text(name) == "self") =>
            {
                return Err(self.violation(node, "extern crate self"));
            }
            "use_declaration" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    self.import(arg, depth, None)?;
                }
                return Ok(());
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                self.import(node, depth, None)?;
            }
            "token_tree" => self.macro_paths(node, depth)?,
            _ => {}
        }
        let depth = depth + usize::from(node.kind() == "mod_item");
        for child in node.named_children(&mut node.walk()) {
            self.visit(child, depth)?;
        }
        Ok(())
    }

    // use の各枝を根から辿る。None は開始前、Some(n) はクレートの根から n 段の位置。
    fn import(&self, node: Node<'_>, depth: usize, start: Option<usize>) -> io::Result<()> {
        let mut segments = Vec::new();
        let mut current = node;
        let list = current.child_by_field_name("list");
        if matches!(
            current.kind(),
            "scoped_use_list" | "use_as_clause" | "use_wildcard"
        ) {
            if let Some(path) = current
                .child_by_field_name("path")
                .or_else(|| current.named_child(0))
            {
                current = path;
            }
        }
        while matches!(
            current.kind(),
            "scoped_identifier" | "scoped_type_identifier"
        ) {
            let Some(path) = current.child_by_field_name("path") else {
                return Ok(());
            };
            if let Some(name) = current.child_by_field_name("name") {
                segments.push(name);
            }
            current = path;
        }
        if current.kind() != "use_list" {
            segments.push(current);
        }
        let pos = self.target(segments.into_iter().rev(), depth, start)?;
        if let Some(group) = list.or_else(|| (current.kind() == "use_list").then_some(current)) {
            for child in group.named_children(&mut group.walk()) {
                if !child.is_extra() {
                    self.import(child, depth, pos)?;
                }
            }
        } else if pos == Some(0) && matches!(node.kind(), "use_as_clause" | "use_wildcard" | "self")
        {
            return Err(self.violation(node, "クレート全体"));
        }
        Ok(())
    }

    fn target<'t>(
        &self,
        segments: impl Iterator<Item = Node<'t>>,
        depth: usize,
        mut pos: Option<usize>,
    ) -> io::Result<Option<usize>> {
        for segment in segments {
            let word = self.text(segment);
            match word {
                "crate" | "$crate" => pos = Some(0),
                "super" => pos = Some(pos.unwrap_or(depth).saturating_sub(1)),
                "self" => pos = Some(pos.unwrap_or(depth)),
                _ if segment.kind() == "token_tree" && word.starts_with('{') => {
                    // マクロ内の use crate::{a::X, b::Y} は枝ごとに同じ位置から辿る。
                    let parts: Vec<_> = segment
                        .children(&mut segment.walk())
                        .filter(|n| !n.is_extra() && !matches!(n.kind(), "{" | "}"))
                        .collect();
                    for branch in parts.split(|n| n.kind() == ",") {
                        self.target(branch.iter().step_by(2).copied(), depth, pos)?;
                    }
                    return Ok(None);
                }
                _ if pos == Some(0) => {
                    if word != self.layer
                        && word != "test_support"
                        && !LAYERS
                            .iter()
                            .any(|(layer, targets)| *layer == self.layer && targets.contains(&word))
                    {
                        return Err(self.violation(segment, word));
                    }
                    return Ok(None);
                }
                _ => return Ok(None),
            }
        }
        Ok(pos)
    }

    // マクロ引数は scoped_identifier ではなく token_tree に分割される。
    fn macro_paths(&self, node: Node<'_>, depth: usize) -> io::Result<()> {
        let parts: Vec<_> = node
            .children(&mut node.walk())
            .filter(|n| !n.is_extra())
            .collect();
        for (i, first) in parts.iter().enumerate() {
            if matches!(self.text(*first), "crate" | "$crate" | "super")
                && parts.get(i + 1).is_some_and(|n| n.kind() == "::")
            {
                self.target(parts[i..].chunks(2).map(|pair| pair[0]), depth, None)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
