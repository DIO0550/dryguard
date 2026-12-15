//! スキャン対象のコードベース。ディレクトリを歩いて対象ファイルを集めるところまでと、
//! git の差分から変わった行を集めるところ（[`diff`]）、index から対象ファイルを読むところ
//! （[`index`]）までを持つ。
//!
//! **`syntax` に I/O を持たせないための入口が、`scan` ではここ。** `location` が
//! 「自分が指すファイルを読む」までを持つのと同じ形で、ここは「対象ファイルのパスを
//! 集める」までを持ち、読んだ結果を渡す先は純粋なまま保つ
//! (rules/coding.md「I/O を持ってよい場所」)。

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::index::IndexSources;

use crate::syntax::swift_package::{MANIFEST_FILE_NAME, is_versioned_manifest_name};
use crate::syntax::tree::Grammar;

pub mod diff;
pub mod index;

/// 走査から外すディレクトリの名前。
///
/// 依存・生成物・ツールの置き場で、**降りると自分のコードではないものどうしを比べる**
/// （SwiftPM の `.build` は `checkouts/` の下に依存パッケージのソースが丸ごと入る。
/// Gradle の `build/generated/`・Maven の `target/generated-sources/` には生成されたソースが入る）。
/// 言語で分けないのは、どの言語を走査するときもこの下を比べる理由が無いため。
///
/// ハードコードのまま置く。`dryguard.toml`（`crate::config`）が読むのは閾値だけで、
/// **この一覧を外から調整したくなった記録はまだ無い**。記録が出てから外へ出す
/// — まだ意味の分かっていないつまみを増やさないため。
const EXCLUDED_DIRECTORY_NAMES: [&str; 10] = [
    "node_modules",
    "dist",
    "build",
    "target",
    ".git",
    ".build",
    ".swiftpm",
    "Pods",
    "DerivedData",
    ".gradle",
];

/// 走査・比較するソースの言語。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLanguage {
    TypeScript,
    Rust,
    Swift,
    Java,
    Auto,
}

impl SourceLanguage {
    /// この言語指定がソースの [`Grammar`] を受け付けるか。
    pub fn accepts(self, grammar: Grammar) -> bool {
        // grammar 側も網羅 `match` にする。「Rust 以外」の否定で書くと、
        // grammar を足したときに TypeScript の走査が黙って拾う。
        match (self, grammar) {
            (
                Self::Auto,
                Grammar::TypeScript | Grammar::Tsx | Grammar::Rust | Grammar::Java | Grammar::Swift,
            ) => true,
            (Self::TypeScript, Grammar::TypeScript | Grammar::Tsx) => true,
            (Self::TypeScript, Grammar::Rust) => false,
            (Self::Rust, Grammar::Rust) => true,
            (Self::Rust, Grammar::TypeScript | Grammar::Tsx) => false,
            (Self::Swift, Grammar::Swift) => true,
            (Self::Swift, Grammar::TypeScript | Grammar::Tsx | Grammar::Rust) => false,
            (Self::Java, Grammar::Java) => true,
            (Self::Java, Grammar::TypeScript | Grammar::Tsx | Grammar::Rust) => false,
            (Self::TypeScript | Self::Rust | Self::Swift, Grammar::Java) => false,
            (Self::TypeScript | Self::Rust | Self::Java, Grammar::Swift) => false,
        }
    }
}

/// チャンクの切り出しと、宣言・参照位置の照合に共通の読み元。
///
/// index のキーは差分と同じく走査の根の綴りを保つ。LSP が返す絶対パスだけを
/// その綴りに戻す。作業ツリーに存在しないファイルもあるため、リンクは辿らない。
#[derive(Debug, Clone, Default)]
pub(crate) enum SourceTree {
    #[default]
    WorkTree,
    Index {
        index: Arc<IndexSources>,
        root: PathBuf,
        absolute_root: PathBuf,
    },
}

impl SourceTree {
    /// 走査対象のファイル。パス順。
    ///
    /// # Errors
    /// 作業ツリーを歩けないとき。
    pub(crate) fn paths_of(
        &self,
        root: &Path,
        language: SourceLanguage,
    ) -> Result<Vec<PathBuf>, CodebaseError> {
        match self {
            Self::WorkTree => source_paths_of(root, language),
            Self::Index { index, .. } => Ok(index.paths()),
        }
    }

    /// 走査対象のパスで読む。読めないファイルは呼び出し元で飛ばす。
    pub(crate) fn source_of(&self, path: &Path) -> io::Result<String> {
        match self {
            Self::WorkTree => source_of(path),
            Self::Index { index, .. } => index.source_of(path),
        }
    }

    /// 走査対象に当たるパスは index に無くてもディスクで補わない。
    /// 未追跡のファイルや index から消したファイルの宣言を採用してしまうため。
    fn indexed_path(&self, path: &Path) -> Option<(&IndexSources, PathBuf)> {
        let Self::Index {
            index,
            root,
            absolute_root,
        } = self
        else {
            return None;
        };
        let relative = path.strip_prefix(absolute_root).ok()?;
        if index::is_under_excluded_directory(relative) {
            return None;
        }
        Some((index, root.join(relative)))
    }

    /// LSP の宣言・参照元を読む。走査外の依存・生成インタフェースはディスクから読む。
    ///
    /// # Errors
    /// 選んだ版が存在しないか、UTF-8 ソースとして読めないとき。
    pub(crate) fn semantic_source_of(&self, path: &Path) -> io::Result<String> {
        if Grammar::of_path(path).is_none() {
            return source_of(path);
        }
        match self.indexed_path(path) {
            Some((index, key)) => index.source_of(&key),
            None => source_of(path),
        }
    }

    /// # Errors
    /// 選んだ版のマニフェストを確認できないか、UTF-8 として読めないとき。
    pub(crate) fn swift_package_manifests_at(
        &self,
        directory: &Path,
    ) -> io::Result<Option<Vec<String>>> {
        match self.indexed_path(&directory.join(MANIFEST_FILE_NAME)) {
            Some((index, key)) => index.swift_package_manifests_at(&key),
            None => swift_package_manifests_at(directory),
        }
    }
}

/// そのディレクトリ以下の TypeScript のソースを、パス順に集める。
///
/// `root` は走査を始めるディレクトリ。`node_modules` などの生成物・依存の置き場
/// （`EXCLUDED_DIRECTORY_NAMES`）は中へ降りない。
///
/// 対象かどうかは、[`Grammar::of_path`] が読める拡張子のうち TypeScript の grammar のものかで
/// 決める。**拡張子の一覧をここに持たない**（持つと、読める拡張子を増やしたときに片方だけが
/// 古くなる）。
///
/// シンボリックリンクは辿らない。**辿ると循環したツリーで走査が終わらない**うえ、
/// 同じファイルを別のパスで 2 回数えることになる。
///
/// Why not（`path.is_dir()` で判定する）: リンクを辿った先の型を返すので、
/// リンクのディレクトリが `true` になる。`entry.file_type()` はリンク自身の型を返す。
///
/// # Errors
///
/// `root` がディレクトリでない / 途中のディレクトリを読めないとき。
pub fn typescript_paths_of(root: &Path) -> Result<Vec<PathBuf>, CodebaseError> {
    source_paths_of(root, SourceLanguage::TypeScript)
}

/// 指定した言語のソースをパス順で集める。
///
/// # Errors
///
/// 根がディレクトリでない / 途中のディレクトリを読めないとき。
pub fn source_paths_of(
    root: &Path,
    language: SourceLanguage,
) -> Result<Vec<PathBuf>, CodebaseError> {
    if !root.is_dir() {
        return Err(CodebaseError::RootNotADirectory {
            root: root.to_path_buf(),
        });
    }

    // パス順に並べるために木の形のまま集める。呼ぶ側が並べ直すと、
    // 「出力の並びは列挙順」がここの歩き方に左右される
    let mut paths = BTreeSet::new();
    let mut pending = vec![root.to_path_buf()];

    while let Some(directory) = pending.pop() {
        for entry in entries_of(&directory)? {
            let path = entry.path();
            let file_type =
                entry
                    .file_type()
                    .map_err(|cause| CodebaseError::DirectoryUnreadable {
                        directory: directory.clone(),
                        cause,
                    })?;

            if file_type.is_dir() {
                if is_excluded(&path) {
                    continue;
                }
                pending.push(path);
                continue;
            }

            let is_readable_source = file_type.is_file()
                && Grammar::of_path(&path).is_some_and(|grammar| language.accepts(grammar));
            if is_readable_source {
                paths.insert(path);
            }
        }
    }

    Ok(paths.into_iter().collect())
}

/// 対象ファイルを丸ごと読む。
///
/// `path` は [`source_paths_of`] が集めたファイル。
///
/// **`syntax` へ渡す前の読み込みをここに閉じる。** 呼び出し側で `fs` を直接叩くと、
/// I/O の置き場所が `codebase` と `location` の 2 つに閉じている形が崩れる
/// (rules/coding.md「I/O を持ってよい場所」)。
///
/// # Errors
///
/// ファイルが開けない / 読めない / UTF-8 として解釈できないとき。
pub fn source_of(path: &Path) -> io::Result<String> {
    fs::read_to_string(path)
}

/// ディレクトリ直下に `Package.swift` があれば、Swift のバージョン別マニフェストと一緒に読む。
///
/// # Errors
/// マニフェストを確認できないとき、または通常の UTF-8 ファイルとして読めないとき。
fn swift_package_manifests_at(directory: &Path) -> io::Result<Option<Vec<String>>> {
    let manifest = directory.join(MANIFEST_FILE_NAME);
    match fs::metadata(&manifest) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut sources = vec![source_of(&manifest)?];
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if is_versioned_manifest_name(&entry.file_name()) && entry.path().metadata()?.is_file() {
            sources.push(source_of(&entry.path())?);
        }
    }
    Ok(Some(sources))
}

/// そのディレクトリの中身。読めなければ、どのディレクトリで失敗したかを持つエラー。
fn entries_of(directory: &Path) -> Result<Vec<fs::DirEntry>, CodebaseError> {
    let unreadable = |cause: io::Error| CodebaseError::DirectoryUnreadable {
        directory: directory.to_path_buf(),
        cause,
    };

    fs::read_dir(directory)
        .map_err(unreadable)?
        .collect::<Result<Vec<fs::DirEntry>, io::Error>>()
        .map_err(unreadable)
}

/// そのディレクトリが走査の対象外か。
fn is_excluded(directory: &Path) -> bool {
    directory.file_name().is_some_and(is_excluded_name)
}

/// その名前が、走査から外すディレクトリの名前か。
fn is_excluded_name(name: &OsStr) -> bool {
    EXCLUDED_DIRECTORY_NAMES
        .iter()
        .any(|excluded| name == *excluded)
}

/// コードベースを走査できなかった理由。
///
/// 2 つに分けているのは利用者が直す先が違うため。根の指定は引数の間違いで、
/// 途中のディレクトリが読めないのは権限などの環境側の問題。
#[derive(Debug)]
pub enum CodebaseError {
    /// 走査の根がディレクトリではない（存在しない場合も含む）。
    RootNotADirectory { root: PathBuf },
    /// 途中のディレクトリを読めなかった。
    DirectoryUnreadable {
        directory: PathBuf,
        cause: io::Error,
    },
}

impl fmt::Display for CodebaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootNotADirectory { root } => {
                write!(formatter, "{} はディレクトリではありません", root.display())
            }
            Self::DirectoryUnreadable { directory, cause } => {
                write!(formatter, "{} を読めません: {cause}", directory.display())
            }
        }
    }
}

impl Error for CodebaseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::RootNotADirectory { .. } => None,
            Self::DirectoryUnreadable { cause, .. } => Some(cause),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/fixtures/` 配下のディレクトリ。
    ///
    /// カレントディレクトリではなくマニフェストの位置から組み立てる
    /// （テストの実行位置に依存させない）。
    fn fixture(relative_path: &str) -> PathBuf {
        PathBuf::from(format!(
            "{}/tests/fixtures/{relative_path}",
            env!("CARGO_MANIFEST_DIR")
        ))
    }

    /// 対象ディレクトリからの相対パス。並びを読みやすくするために揃える。
    fn relative_paths_of(root: &Path, paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|path| {
                path.strip_prefix(root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn test_source_language_other_than_swift_and_auto_does_not_accept_swift() {
        // 対照は `SourceLanguage::Swift`。`auto` と同じ受け付ける腕へ写し違えると、
        // `--lang ts` / `--lang rust` / `--lang java` の走査に Swift のチャンクが混ざる
        assert!(SourceLanguage::Swift.accepts(Grammar::Swift));
        assert!(!SourceLanguage::TypeScript.accepts(Grammar::Swift));
        assert!(!SourceLanguage::Rust.accepts(Grammar::Swift));
        assert!(!SourceLanguage::Java.accepts(Grammar::Swift));
    }

    #[test]
    fn test_typescript_paths_of_a_directory_returns_every_typescript_file_in_path_order() {
        let root = fixture("scan");

        let paths = typescript_paths_of(&root).expect("フィクスチャのディレクトリはある");

        assert_eq!(
            relative_paths_of(&root, &paths),
            vec![
                "src/billing/discount.ts",
                "src/billing/invoice.ts",
                "src/inventory/reorder.ts",
                "src/inventory/stock.ts",
                "src/report/Badge.tsx",
                "src/shared/adder.ts",
                "src/shared/counter.mts",
                "src/shared/rate.d.mts",
            ]
        );
    }

    #[test]
    fn test_typescript_paths_of_a_directory_leaves_out_the_excluded_directories() {
        // 対照は同じフィクスチャの src/。除外が効かないと node_modules と dist の
        // 関数まで比較の対象になる
        let root = fixture("scan");

        let paths = typescript_paths_of(&root).expect("フィクスチャのディレクトリはある");

        let relative = relative_paths_of(&root, &paths);
        assert!(
            !relative
                .iter()
                .any(|path| path.starts_with("node_modules/") || path.starts_with("dist/")),
            "除外したディレクトリのファイルが混ざっている: {relative:?}"
        );
        assert!(
            relative.iter().any(|path| path.starts_with("src/")),
            "除外の対象でないディレクトリは残る: {relative:?}"
        );
    }

    #[test]
    fn test_typescript_paths_of_a_directory_does_not_walk_into_a_symlinked_directory() {
        // 対照はリンク先の実体（src/billing）。実体のファイルは出るが、リンク経由の
        // パスでは出ない。`entry.file_type()` はリンク自身の型を返すのでこうなるが、
        // `path.is_dir()` に書き換えるとリンクを辿り、循環したツリーで走査が終わらなくなる
        let root = fixture("scan");

        let paths = typescript_paths_of(&root).expect("フィクスチャのディレクトリはある");

        let relative = relative_paths_of(&root, &paths);
        assert!(
            !relative
                .iter()
                .any(|path| path.starts_with("src/linked-billing/")),
            "リンク経由のパスで同じファイルを 2 回数えている: {relative:?}"
        );
        assert!(
            relative.contains(&"src/billing/discount.ts".to_owned()),
            "リンク先の実体は走査に出る: {relative:?}"
        );
    }

    #[test]
    fn test_typescript_paths_of_a_directory_returns_tsx_as_well_as_ts() {
        // `.tsx` を落とすと、JSX を書くリポジトリでは対象が丸ごと抜ける
        let root = fixture("scan");

        let paths = typescript_paths_of(&root).expect("フィクスチャのディレクトリはある");

        let relative = relative_paths_of(&root, &paths);
        assert!(
            relative.contains(&"src/report/Badge.tsx".to_owned()),
            "`.tsx` が対象に入っていない: {relative:?}"
        );
    }

    #[test]
    fn test_typescript_paths_of_a_directory_returns_mts_as_well_as_ts() {
        // `.mts` を落とすと、ESM を拡張子で分けて書くリポジトリでは対象が丸ごと抜ける。
        // 宣言ファイル（`.d.mts`）も同じ拡張子の一覧で決まるので、一緒に入る
        let root = fixture("scan");

        let paths = typescript_paths_of(&root).expect("フィクスチャのディレクトリはある");

        let relative = relative_paths_of(&root, &paths);
        assert!(
            relative.contains(&"src/shared/counter.mts".to_owned()),
            "`.mts` が対象に入っていない: {relative:?}"
        );
        assert!(
            relative.contains(&"src/shared/rate.d.mts".to_owned()),
            "`.d.mts` が対象に入っていない: {relative:?}"
        );
    }

    #[test]
    fn test_typescript_paths_of_a_directory_leaves_out_files_with_another_extension() {
        // 対照は上の 2 つ。フィクスチャの src/notes.md は同じディレクトリにあるが、
        // 読める拡張子ではないので対象にならない
        let root = fixture("scan");

        let paths = typescript_paths_of(&root).expect("フィクスチャのディレクトリはある");

        let relative = relative_paths_of(&root, &paths);
        assert!(
            !relative.iter().any(|path| path.ends_with(".md")),
            "読めない拡張子が混ざっている: {relative:?}"
        );
    }

    #[test]
    fn test_source_paths_of_auto_includes_java_files() {
        // `auto` が `.java` を拾わないと、CLI が jdtls を選んでも `scan --lang auto` では
        // Java の候補ペアが 1 組もできない
        let root = fixture("language-scan");

        let paths =
            source_paths_of(&root, SourceLanguage::Auto).expect("フィクスチャのディレクトリはある");

        assert_eq!(
            relative_paths_of(&root, &paths),
            vec!["Discount.java", "a.rs", "a.ts", "b.rs", "b.ts"]
        );
    }

    #[test]
    fn test_source_paths_of_auto_includes_swift_files() {
        // `auto` が `.swift` を拾わないと、CLI が sourcekit-lsp を選んでも `scan --lang auto` では
        // Swift の候補ペアが 1 組もできない。同じディレクトリの `.ts` / `.rs` も一緒に集める
        let root = fixture("swift-scan/Sources");

        let paths =
            source_paths_of(&root, SourceLanguage::Auto).expect("フィクスチャのディレクトリはある");

        assert_eq!(
            relative_paths_of(&root, &paths),
            vec!["App/Rate.swift", "App/rate.rs", "App/rate.ts"]
        );
    }

    #[test]
    fn test_source_paths_of_swift_returns_only_swift_files() {
        // 対照は同じディレクトリの `.ts` / `.rs`。`SourceLanguage::Swift` の走査が他の grammar まで
        // 拾うと、Swift のチャンクどうしの比較に TypeScript・Rust のチャンクが混ざる
        let root = fixture("swift-scan/Sources");

        let paths = source_paths_of(&root, SourceLanguage::Swift)
            .expect("フィクスチャのディレクトリはある");

        assert_eq!(relative_paths_of(&root, &paths), vec!["App/Rate.swift"]);
    }

    #[test]
    fn test_source_paths_of_swift_leaves_out_the_package_manager_and_build_directories() {
        // 対照は Sources/ の `.swift`。`.build/checkouts/` には依存パッケージのソースが丸ごと
        // 入るので、降りると依存のコードどうしを比べる。`.swiftpm` / `Pods` / `DerivedData` にも
        // 置いておき、一覧から 1 つ落としただけで落ちるようにする
        let root = fixture("swift-scan");

        let paths = source_paths_of(&root, SourceLanguage::Swift)
            .expect("フィクスチャのディレクトリはある");

        assert_eq!(
            relative_paths_of(&root, &paths),
            vec!["Sources/App/Rate.swift"]
        );
    }

    #[test]
    fn test_source_paths_of_java_returns_only_java_files() {
        // 対照は同じディレクトリの `.ts` / `.tsx` / `.rs` / `.swift` / `.py`。`SourceLanguage::Java` の
        // 走査が他の grammar まで拾うと、Java のチャンクどうしの比較に他の言語のチャンクが混ざる
        let root = fixture("java-scan/src/main/java");

        let paths =
            source_paths_of(&root, SourceLanguage::Java).expect("フィクスチャのディレクトリはある");

        assert_eq!(relative_paths_of(&root, &paths), vec!["app/Rate.java"]);
    }

    #[test]
    fn test_source_paths_of_java_leaves_out_the_build_tool_directories() {
        // 対照は src/main/java/ の `.java`。Gradle の `build/generated/` と Maven の
        // `target/generated-sources/` には生成されたソースが入るので、降りると生成物どうしを比べる。
        // `.gradle/` にも置き、一覧から 1 つ落としただけで落ちるようにする
        let root = fixture("java-scan");

        let paths =
            source_paths_of(&root, SourceLanguage::Java).expect("フィクスチャのディレクトリはある");

        assert_eq!(
            relative_paths_of(&root, &paths),
            vec!["src/main/java/app/Rate.java"]
        );
    }

    #[test]
    fn test_typescript_paths_of_a_missing_directory_reports_the_root_it_was_given() {
        let root = fixture("scan/missing");

        let result = typescript_paths_of(&root);

        let Err(CodebaseError::RootNotADirectory { root: reported }) = result else {
            panic!("ディレクトリでない根は RootNotADirectory になる");
        };
        assert_eq!(reported, root, "受け取った根をそのまま持つ");
    }

    #[test]
    fn test_typescript_paths_of_a_file_reports_that_it_is_not_a_directory() {
        // 対照は上のテスト。存在しないのではなく、あるがディレクトリではない
        let root = fixture("scan/src/billing/discount.ts");

        let result = typescript_paths_of(&root);

        assert!(
            matches!(result, Err(CodebaseError::RootNotADirectory { .. })),
            "ファイルを根に渡しても走査は始まらない"
        );
    }
}
