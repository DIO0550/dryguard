//! `dryguard.toml` の `[domains]` が宣言したドメインと、ファイルがどの宣言に当たるか。
//!
//! 宣言はパスの glob で、`dryguard.toml` を置いたディレクトリからの相対で書く
//! （`docs/dryguard-plan.md`「Stage 3: 分類」）。**宣言がディレクトリからの推定に勝つ** —
//! 宣言に当たったファイルは、モジュール距離・呼び出し元・呼び出し先のどれでも、
//! ディレクトリの代わりに宣言の名前で数える。
//!
//! **I/O を持たない。** 読むのは `crate::config`、当てるのは `pipeline` と
//! `semantics::domain` で、ここはパスの綴りだけを見る
//! （`rules/coding.md`「I/O を持ってよい場所」）。
//!
//! **Why not（`crate::config` に置く）**: 判定の材料（`classification::signal`）と
//! `semantics` がこの型を持つので、`config` に置くと `classification` が `config` を
//! 知ることになる（`rules/architecture.md`「依存方向のルール」）。

use std::error::Error;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

/// パスの区切り。glob も照合する相手も `/` で段を分ける。
const SEPARATOR: char = '/';

/// 1 つの段の中の、任意の綴りに当たる印。
const WILDCARD: char = '*';

/// 0 段以上の段に当たる印。段 1 つをまるごと占めるときだけ意味を持つ。
const ANY_DEPTH: &str = "**";

/// glob として読まない文字。
///
/// **一覧に無い書き方を `Err` に倒す。** `?` や `{a,b}` を黙って文字どおりに読むと、
/// 書いた利用者には**宣言したのに当たらない**として現れ、それを確かめる手立てが無い
/// （`crate::config` が知らない綴りを `Err` にしているのと同じ向き）。
const UNSUPPORTED_CHARACTERS: [char; 6] = ['?', '[', ']', '{', '}', '\\'];

/// ドメインの名前。`[domains]` のキーに書かれた綴り。
///
/// **綴れる文字を TOML の裸のキーに閉じる**（英数字・`_`・`-`）。引用符で囲んだキーを
/// 読まない代わりに、読める綴りの外は作れないようにしておく
/// (`rules/coding.md`「生成時に検証し、不正な値を存在させない」)。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainName(String);

impl DomainName {
    /// 綴りを確かめてドメインの名前にする。
    ///
    /// 空、または英数字・`_`・`-` 以外を含むときは作れないので `None` を返す。
    pub fn new(spelling: &str) -> Option<Self> {
        let is_bare_key = !spelling.is_empty()
            && spelling
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_-".contains(character));
        if !is_bare_key {
            return None;
        }
        Some(Self(spelling.to_owned()))
    }

    /// 名前の綴り。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DomainName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// ドメインに属するファイルを指す glob 1 つ。
///
/// 書けるのは `**`（0 段以上）と `*`（1 つの段の中の任意の綴り）だけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainPattern {
    spelling: String,
    segments: Vec<PatternSegment>,
}

/// glob の 1 段。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternSegment {
    /// `**`。0 段以上に当たる。
    AnyDepth,
    /// それ以外。`*` で区切った綴りの並びで、`*` の間は任意の綴りに当たる。
    ///
    /// **区切った形で持つ**のは、照合のたびに `*` を探し直さないため。
    /// `invoice*.ts` なら `["invoice", ".ts"]`。
    Name(Vec<String>),
}

impl DomainPattern {
    /// 書かれたままの綴り。
    pub fn as_str(&self) -> &str {
        &self.spelling
    }

    /// 根からの相対の段の並びに当たるか。
    fn matches(&self, components: &[&str]) -> bool {
        segments_match(&self.segments, components)
    }
}

impl FromStr for DomainPattern {
    type Err = DomainPatternError;

    fn from_str(spelling: &str) -> Result<Self, Self::Err> {
        if spelling.is_empty() {
            return Err(DomainPatternError::Empty);
        }
        if spelling.starts_with(SEPARATOR) {
            return Err(DomainPatternError::Absolute(spelling.to_owned()));
        }
        if let Some(character) = spelling
            .chars()
            .find(|character| UNSUPPORTED_CHARACTERS.contains(character))
        {
            return Err(DomainPatternError::UnsupportedCharacter {
                pattern: spelling.to_owned(),
                character,
            });
        }

        let segments = spelling
            .split(SEPARATOR)
            .map(|segment| segment_of(spelling, segment))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            spelling: spelling.to_owned(),
            segments,
        })
    }
}

/// glob の 1 段を読む。
///
/// # Errors
///
/// 空の段（`a//b` / 末尾の `/`）・`.` / `..`・`**` を段の一部に書いたとき。
fn segment_of(pattern: &str, segment: &str) -> Result<PatternSegment, DomainPatternError> {
    if segment.is_empty() {
        return Err(DomainPatternError::EmptySegment(pattern.to_owned()));
    }
    // 起点の外を指す書き方を読まない。照合する側は起点の外のファイルを
    // どの宣言にも当てないので、書けても決して当たらない
    if segment == "." || segment == ".." {
        return Err(DomainPatternError::RelativeSegment(pattern.to_owned()));
    }
    if segment == ANY_DEPTH {
        return Ok(PatternSegment::AnyDepth);
    }
    // `a**b` を `a*b` と同じに読むか、段を越えるかは glob の実装ごとに違う。
    // どちらかを黙って選ばない
    if segment.contains(ANY_DEPTH) {
        return Err(DomainPatternError::PartialAnyDepth(pattern.to_owned()));
    }

    Ok(PatternSegment::Name(
        segment.split(WILDCARD).map(str::to_owned).collect(),
    ))
}

/// glob の段の並びが、パスの段の並びに当たるか。
fn segments_match(segments: &[PatternSegment], components: &[&str]) -> bool {
    let mut remaining = components;
    for (index, segment) in segments.iter().enumerate() {
        let pieces = match segment {
            PatternSegment::AnyDepth => {
                return segments_match_after_first_any_depth(&segments[index + 1..], remaining);
            }
            PatternSegment::Name(pieces) => pieces,
        };
        let Some((component, rest)) = remaining.split_first() else {
            return false;
        };
        if !name_matches(pieces, component) {
            return false;
        }
        remaining = rest;
    }
    remaining.is_empty()
}

/// 最初の `**` とその後ろの `segments` を、前置部分を除いた `components` に照合する。
fn segments_match_after_first_any_depth(segments: &[PatternSegment], components: &[&str]) -> bool {
    let mut remaining = components;
    // パス全体に当てるので、後置の名前段はパスの末尾から位置が一意に決まる。
    for (index, segment) in segments.iter().enumerate().rev() {
        let pieces = match segment {
            PatternSegment::AnyDepth => {
                return segments_match_between_any_depths(&segments[..index], remaining);
            }
            PatternSegment::Name(pieces) => pieces,
        };
        let Some((component, rest)) = remaining.split_last() else {
            return false;
        };
        if !name_matches(pieces, component) {
            return false;
        }
        remaining = rest;
    }
    // `**` が最初の 1 つだけなら、残った段をすべて取れる。状態表は要らない。
    true
}

/// 最初と最後の `**` の間の `segments` を、固定部分を除いた `components` に照合する。
///
/// パスの各接頭辞に当たるかだけを持つので、異なる `**` の割り当てで同じ照合状態を
/// 再探索しない。名前の照合を除けば、パターンの 1 段ごとの状態更新は
/// パスの段数 + 1 に比例する時間が上限。
fn segments_match_between_any_depths(segments: &[PatternSegment], components: &[&str]) -> bool {
    if segments.is_empty() {
        return true;
    }

    // 最初の `**` は、0 段からパスの残り全部までのどの接頭辞にも当たる。
    let mut reachable = vec![true; components.len() + 1];
    for segment in segments {
        match segment {
            PatternSegment::AnyDepth => {
                let Some(first) = reachable.iter().position(|&matches| matches) else {
                    return false;
                };
                reachable[first..].fill(true);
            }
            PatternSegment::Name(pieces) => {
                // 1 段短い接頭辞の更新前の値を読むため、後ろから書き換える。
                for (index, component) in components.iter().enumerate().rev() {
                    reachable[index + 1] = reachable[index] && name_matches(pieces, component);
                }
                reachable[0] = false;
            }
        }
    }
    // 中間部分がどこまで当たっても、最後の `**` が残りを引き受けられる。
    reachable.into_iter().any(|matched| matched)
}

/// `*` で区切った綴りの並びが、段の名前 1 つに当たるか。
///
/// 先頭の綴りは名前の頭に、末尾の綴りは名前の尻に、間の綴りはその間に順に現れればよい。
fn name_matches(pieces: &[String], name: &str) -> bool {
    #[cfg(test)]
    tests::record_name_comparison(pieces, name);

    let Some((first, rest)) = pieces.split_first() else {
        return name.is_empty();
    };
    let Some(after_first) = name.strip_prefix(first.as_str()) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        // `*` を含まない段。名前がそのまま一致しなければならない
        return after_first.is_empty();
    };

    let mut remaining = after_first;
    for piece in middle {
        let Some(found) = remaining.find(piece.as_str()) else {
            return false;
        };
        remaining = &remaining[found + piece.len()..];
    }
    remaining.ends_with(last.as_str())
}

/// glob を読めなかった理由。
///
/// **直す先ごとに分ける**（`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainPatternError {
    /// 空の綴り。
    Empty,
    /// `/` で始まる。起点（`dryguard.toml` を置いたディレクトリ）からの相対で書く。
    Absolute(String),
    /// 空の段がある（`a//b` / 末尾の `/`）。
    EmptySegment(String),
    /// `.` か `..` の段がある。
    RelativeSegment(String),
    /// `**` を段の一部に書いた（`a**b`）。
    PartialAnyDepth(String),
    /// `**` と `*` のほかに、glob として読まない文字を書いた。
    UnsupportedCharacter {
        /// 書かれていた glob。
        pattern: String,
        /// 読まなかった文字。
        character: char,
    },
}

impl fmt::Display for DomainPatternError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "空の glob は書けません"),
            Self::Absolute(pattern) => write!(
                formatter,
                "glob は dryguard.toml を置いたディレクトリからの相対で書きます: {pattern}"
            ),
            Self::EmptySegment(pattern) => write!(formatter, "glob に空の段があります: {pattern}"),
            Self::RelativeSegment(pattern) => {
                write!(formatter, "glob に . / .. の段は書けません: {pattern}")
            }
            Self::PartialAnyDepth(pattern) => write!(
                formatter,
                "** は段をまるごと占めるときだけ書けます: {pattern}"
            ),
            Self::UnsupportedCharacter { pattern, character } => write!(
                formatter,
                "glob として読めない文字です（書けるのは ** と *）: {character} ({pattern})"
            ),
        }
    }
}

impl Error for DomainPatternError {}

/// ドメインの宣言 1 つ。名前と、そのドメインに属するファイルを指す glob。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainDeclaration {
    name: DomainName,
    patterns: Vec<DomainPattern>,
}

impl DomainDeclaration {
    /// 名前と glob を組にする。
    ///
    /// glob が 1 つも無ければ作れないので `None` を返す。**何も指さない宣言を
    /// 作らせない** — 書いた利用者には宣言したのに効かないとして現れる。
    pub fn new(name: DomainName, patterns: Vec<DomainPattern>) -> Option<Self> {
        if patterns.is_empty() {
            return None;
        }
        Some(Self { name, patterns })
    }

    /// 宣言したドメインの名前。
    pub fn name(&self) -> &DomainName {
        &self.name
    }
}

/// `[domains]` が宣言したドメインの一覧と、glob の起点。
///
/// 宣言が 1 つも無いときも作れる（[`Self::default`]）。そのときはどのファイルも
/// 宣言に当たらず、**ディレクトリからの推定だけで今までと同じ判定になる**。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainDeclarations {
    root: PathBuf,
    declarations: Vec<DomainDeclaration>,
}

impl DomainDeclarations {
    /// 起点と宣言の一覧を組にする。
    ///
    /// `root` は glob の起点（`dryguard.toml` を置いたディレクトリ）の絶対パス。
    /// 綴りの上で `.` / `..` を畳んでから持つ。
    pub fn new(root: &Path, declarations: Vec<DomainDeclaration>) -> Self {
        Self {
            root: lexically_normalized(root).unwrap_or_else(|| root.to_path_buf()),
            declarations,
        }
    }

    /// 宣言が 1 つも無いか。
    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    /// そのファイルが当たる宣言の名前。どの宣言にも当たらなければ `None`。
    ///
    /// `path` は絶対パスか、**起点からの相対パス**。`dryguard` は設定をカレントディレクトリ
    /// から読み（`main.rs` の `CONFIG_DIRECTORY`）、引数のパスもカレントディレクトリからの
    /// 相対なので、相対パスは起点からの相対として読めば揃う。
    ///
    /// 起点の外のファイル・段の名前が UTF-8 でないファイルは、どの宣言にも当たらない。
    ///
    /// # Errors
    ///
    /// 名前の違う 2 つの宣言に当たったとき。**黙ってどちらかを選ばない**
    /// （書いた順で決めると、並べ替えただけで判定が変わる）。
    pub fn declared_domain_of(&self, path: &Path) -> Result<Option<&DomainName>, AmbiguousDomain> {
        if self.declarations.is_empty() {
            return Ok(None);
        }
        let Some(components) = self.components_from_root_of(path) else {
            return Ok(None);
        };
        let components: Vec<&str> = components.iter().map(String::as_str).collect();

        let mut matched = self.declarations.iter().filter(|declaration| {
            declaration
                .patterns
                .iter()
                .any(|pattern| pattern.matches(&components))
        });
        let Some(first) = matched.next() else {
            return Ok(None);
        };
        if let Some(second) = matched.find(|declaration| declaration.name != first.name) {
            return Err(AmbiguousDomain {
                path: path.to_path_buf(),
                domains: [first.name.clone(), second.name.clone()],
            });
        }
        Ok(Some(&first.name))
    }

    /// 起点からの相対の段の並び。起点の外・UTF-8 でない段を含むときは `None`。
    fn components_from_root_of(&self, path: &Path) -> Option<Vec<String>> {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let normalized = lexically_normalized(&absolute)?;
        let relative = normalized.strip_prefix(&self.root).ok()?;

        relative
            .components()
            .map(|component| component.as_os_str().to_str().map(str::to_owned))
            .collect()
    }
}

/// `.` を落とし、`..` で 1 段戻した綴り。ファイルシステムを見ない。
///
/// 根より上へ戻ろうとしたときは `None`。
///
/// **Why not（`fs::canonicalize`）**: I/O を持つことになり、しかも**存在しないファイルを
/// 照合できなくなる**（参照元のパスはサーバが返した綴りで、ここで確かめる理由が無い）。
fn lexically_normalized(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let has_parent = normalized.parent().is_some() && normalized.pop();
                if !has_parent {
                    return None;
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    Some(normalized)
}

/// 1 つのファイルが、名前の違う 2 つの宣言に当たった。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguousDomain {
    path: PathBuf,
    domains: [DomainName; 2],
}

impl AmbiguousDomain {
    /// 2 つの宣言に当たったファイル。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 当たった宣言のうち、書かれた順で先の 2 つ。
    pub fn domains(&self) -> &[DomainName; 2] {
        &self.domains
    }
}

impl fmt::Display for AmbiguousDomain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [first, second] = &self.domains;
        write!(
            formatter,
            "{} が dryguard.toml の 2 つのドメインの宣言に当たります: {first} / {second}",
            self.path.display()
        )
    }
}

impl Error for AmbiguousDomain {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::declarations_of;
    use std::cell::RefCell;
    use std::collections::HashSet;

    // 同じ名前が別の段にも現れるので、比較する段の組をアドレスで区別する。
    type NameComparison = (*const String, *const u8);

    thread_local! {
        static NAME_COMPARISONS: RefCell<Option<Vec<NameComparison>>> = const { RefCell::new(None) };
    }

    pub(super) fn record_name_comparison(pieces: &[String], name: &str) {
        NAME_COMPARISONS.with_borrow_mut(|comparisons| {
            if let Some(comparisons) = comparisons {
                comparisons.push((pieces.as_ptr(), name.as_ptr()));
            }
        });
    }

    fn name(spelling: &str) -> DomainName {
        DomainName::new(spelling).expect("テストが渡す名前は裸のキー")
    }

    fn declarations(declared: &[(&str, &[&str])]) -> DomainDeclarations {
        declarations_of(declared)
    }

    fn declared(declarations: &DomainDeclarations, path: &str) -> Option<String> {
        declarations
            .declared_domain_of(Path::new(path))
            .expect("テストが渡すパスは 2 つの宣言に当たらない")
            .map(|domain| domain.as_str().to_owned())
    }

    fn billing_by(patterns: &[&str], path: &str) -> Option<String> {
        declared(&declarations(&[("billing", patterns)]), path)
    }

    fn billing_with_name_comparisons(
        pattern: &str,
        path: &str,
    ) -> (Option<String>, Vec<NameComparison>) {
        NAME_COMPARISONS.replace(Some(Vec::new()));
        let domain = billing_by(&[pattern], path);
        let comparisons = NAME_COMPARISONS
            .replace(None)
            .expect("比較回数の記録を始めてから照合する");
        assert!(!comparisons.is_empty(), "名前の照合を記録できなかった");
        (domain, comparisons)
    }

    #[test]
    fn test_domain_name_accepts_a_bare_key() {
        assert_eq!(name("billing-core_2").as_str(), "billing-core_2");
    }

    #[test]
    fn test_domain_name_rejects_a_spelling_that_is_not_a_bare_key() {
        // 対照は上のテスト。`.` を含むと TOML ではドットつきのキーになる
        assert_eq!(DomainName::new("billing.core"), None);
        assert_eq!(DomainName::new(""), None);
    }

    #[test]
    fn test_any_depth_matches_files_at_every_depth_below_the_directory() {
        assert_eq!(
            billing_by(&["src/billing/**"], "/repo/src/billing/invoice.ts"),
            Some("billing".to_owned())
        );
        assert_eq!(
            billing_by(&["src/billing/**"], "/repo/src/billing/tax/rate.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_any_depth_does_not_match_a_sibling_directory() {
        assert_eq!(
            billing_by(&["src/billing/**"], "/repo/src/inventory/stock.ts"),
            None
        );
    }

    #[test]
    fn test_any_depth_in_the_middle_matches_zero_directories() {
        // `src/**/invoice*.ts` は `src/invoice.ts` にも当たる
        assert_eq!(
            billing_by(&["src/**/invoice*.ts"], "/repo/src/invoice.ts"),
            Some("billing".to_owned())
        );
        assert_eq!(
            billing_by(
                &["src/**/invoice*.ts"],
                "/repo/src/services/invoiceService.ts"
            ),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_single_any_depth_checks_each_fixed_name_at_most_once() {
        let pattern = "src/**/billing/reports/monthly/invoice*.ts";
        let fixed_names = pattern
            .split('/')
            .filter(|&segment| segment != "**")
            .count();
        for path in [
            "src/billing/reports/monthly/invoice.ts",
            "src/archive/2026/billing/reports/monthly/invoice.ts",
        ] {
            let (domain, comparisons) = billing_with_name_comparisons(pattern, path);

            assert_eq!(domain, Some("billing".to_owned()));
            assert!(
                comparisons.len() <= fixed_names,
                "{path}: {} 回",
                comparisons.len()
            );
        }
    }

    #[test]
    fn test_fixed_prefix_and_suffix_cannot_reuse_a_path_component() {
        let patterns = &["src/reports/**/reports/summary.ts"];

        assert_eq!(billing_by(patterns, "src/reports/summary.ts"), None);
        assert_eq!(
            billing_by(patterns, "src/reports/archive/reports/summary.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_wrong_suffix_limits_name_comparisons_with_multiple_any_depths() {
        let pattern = "src/**/billing/**/reports/monthly/invoice*.ts";
        let anchored_names = ["src", "reports", "monthly", "invoice*.ts"].len();
        let (domain, comparisons) = billing_with_name_comparisons(
            pattern,
            "src/archive/billing/2026/reports/monthly/invoice.md",
        );

        assert_eq!(domain, None);
        assert!(
            comparisons.len() <= anchored_names,
            "{} 回",
            comparisons.len()
        );
        assert_eq!(
            billing_by(
                &[pattern],
                "src/archive/billing/2026/reports/monthly/invoice.ts"
            ),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_multiple_any_depths_do_not_recheck_names_on_a_path_that_does_not_match() {
        let pattern = "src/**/billing/**/reports/**/summary.ts";
        let (domain, comparisons) = billing_with_name_comparisons(
            pattern,
            "src/legacy/reports/billing/2026/billing/archive/summary.ts",
        );
        let unique_comparisons: HashSet<_> = comparisons.iter().copied().collect();

        assert_eq!(domain, None);
        assert_eq!(comparisons.len(), unique_comparisons.len());
        assert_eq!(
            billing_by(&[pattern], "src/legacy/billing/2026/reports/may/summary.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_adjacent_any_depths_match_zero_or_more_directories() {
        let patterns = &["src/**/**/invoice.ts"];

        assert_eq!(
            billing_by(patterns, "src/invoice.ts"),
            Some("billing".to_owned())
        );
        assert_eq!(
            billing_by(patterns, "src/billing/tax/invoice.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_separated_any_depths_can_match_a_later_occurrence_of_a_named_directory() {
        assert_eq!(
            billing_by(
                &["src/**/billing/issued/**/invoice*.ts"],
                "src/billing/draft/billing/issued/2026/invoiceMay.ts"
            ),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_separated_any_depths_still_require_a_match_to_the_end_of_the_path() {
        let patterns = &["src/**/billing/**/report"];

        assert_eq!(billing_by(patterns, "src/billing/report/notes.md"), None);
        assert_eq!(
            billing_by(patterns, "src/billing/report"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_a_later_any_depth_does_not_skip_a_required_named_directory() {
        let patterns = &["src/**/billing/**/report"];

        assert_eq!(billing_by(patterns, "src/inventory/report"), None);
        assert_eq!(
            billing_by(patterns, "src/inventory/billing/report"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_any_depths_match_an_empty_remainder_but_a_named_segment_does_not() {
        assert_eq!(
            billing_by(&["src/billing/**/**"], "src/billing"),
            Some("billing".to_owned())
        );
        assert_eq!(
            billing_by(&["src/billing/**/**/invoice.ts"], "src/billing"),
            None
        );
    }

    #[test]
    fn test_pattern_without_any_depth_requires_exactly_the_named_path() {
        let patterns = &["src/billing/report"];

        assert_eq!(billing_by(patterns, "src/billing"), None);
        assert_eq!(billing_by(patterns, "src/billing/report/notes.md"), None);
        assert_eq!(
            billing_by(patterns, "src/billing/report"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_wildcard_does_not_cross_a_directory() {
        // `*` は 1 つの段の中だけ。越えるなら `**` を書く
        assert_eq!(
            billing_by(&["src/*.ts"], "/repo/src/billing/invoice.ts"),
            None
        );
        assert_eq!(
            billing_by(&["src/*.ts"], "/repo/src/invoice.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_wildcard_keeps_the_text_on_both_sides() {
        assert_eq!(
            billing_by(
                &["src/**/invoice*.ts"],
                "/repo/src/services/productService.ts"
            ),
            None
        );
        assert_eq!(
            billing_by(&["src/**/invoice*.ts"], "/repo/src/models/invoice.tsx"),
            None,
            "末尾の綴りは名前の尻に当たる"
        );
    }

    #[test]
    fn test_wildcards_between_texts_match_them_in_order() {
        assert_eq!(
            billing_by(&["src/*voice*Service*"], "/repo/src/invoiceService.ts"),
            Some("billing".to_owned())
        );
        assert_eq!(
            billing_by(&["src/*Service*voice*"], "/repo/src/invoiceService.ts"),
            None
        );
    }

    #[test]
    fn test_wildcard_does_not_let_prefix_and_suffix_overlap() {
        // `ab*ba` に `aba` は当たらない（頭の ab と尻の ba が a を取り合う）
        assert_eq!(billing_by(&["ab*ba"], "/repo/aba"), None);
        assert_eq!(
            billing_by(&["ab*ba"], "/repo/abba"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_relative_path_is_read_from_the_root() {
        assert_eq!(
            billing_by(&["src/billing/**"], "src/billing/invoice.ts"),
            Some("billing".to_owned())
        );
        assert_eq!(
            billing_by(&["src/billing/**"], "./src/inventory/../billing/invoice.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_file_outside_the_root_matches_no_declaration() {
        // 起点の外から相対で書いた綴りに当ててしまうと、別のリポジトリの
        // 同じ名前のディレクトリが宣言に入る
        assert_eq!(
            billing_by(&["**"], "/elsewhere/src/billing/invoice.ts"),
            None
        );
        assert_eq!(billing_by(&["**"], "../elsewhere/invoice.ts"), None);
        assert_eq!(
            billing_by(&["**"], "/repo/src/invoice.ts"),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_file_matching_no_declaration_has_no_declared_domain() {
        let declarations = declarations(&[
            ("billing", &["src/billing/**"]),
            ("inventory", &["src/inventory/**"]),
        ]);

        assert_eq!(declared(&declarations, "/repo/src/shared/format.ts"), None);
        assert_eq!(
            declared(&declarations, "/repo/src/inventory/stock.ts"),
            Some("inventory".to_owned())
        );
    }

    #[test]
    fn test_no_declarations_match_no_file() {
        let declarations = DomainDeclarations::default();

        assert!(declarations.is_empty());
        assert_eq!(declared(&declarations, "src/billing/invoice.ts"), None);
    }

    #[test]
    fn test_file_matching_two_declarations_is_an_error_naming_both() {
        let declarations = declarations(&[
            ("billing", &["src/billing/**"]),
            ("reporting", &["src/**/report*.ts"]),
        ]);

        let error = declarations
            .declared_domain_of(Path::new("/repo/src/billing/report.ts"))
            .expect_err("2 つの宣言に当たるファイルを黙ってどちらかへ寄せない");

        assert_eq!(error.domains(), &[name("billing"), name("reporting")]);
        assert_eq!(error.path(), Path::new("/repo/src/billing/report.ts"));
    }

    #[test]
    fn test_file_matching_two_patterns_of_one_declaration_is_not_an_error() {
        // 対照は上のテスト。名前が同じなら食い違いは無い
        assert_eq!(
            billing_by(
                &["src/billing/**", "src/**/invoice*.ts"],
                "/repo/src/billing/invoice.ts"
            ),
            Some("billing".to_owned())
        );
    }

    #[test]
    fn test_declaration_without_patterns_cannot_be_built() {
        assert_eq!(DomainDeclaration::new(name("billing"), Vec::new()), None);
    }

    #[test]
    fn test_pattern_that_is_empty_is_an_error() {
        assert_eq!("".parse::<DomainPattern>(), Err(DomainPatternError::Empty));
    }

    #[test]
    fn test_pattern_starting_from_the_filesystem_root_is_an_error() {
        assert_eq!(
            "/src/**".parse::<DomainPattern>(),
            Err(DomainPatternError::Absolute("/src/**".to_owned()))
        );
    }

    #[test]
    fn test_pattern_with_an_empty_segment_is_an_error() {
        assert_eq!(
            "src/billing/".parse::<DomainPattern>(),
            Err(DomainPatternError::EmptySegment("src/billing/".to_owned()))
        );
    }

    #[test]
    fn test_pattern_with_a_relative_segment_is_an_error() {
        assert_eq!(
            "../src/**".parse::<DomainPattern>(),
            Err(DomainPatternError::RelativeSegment("../src/**".to_owned()))
        );
    }

    #[test]
    fn test_pattern_with_any_depth_inside_a_segment_is_an_error() {
        assert_eq!(
            "src/a**b".parse::<DomainPattern>(),
            Err(DomainPatternError::PartialAnyDepth("src/a**b".to_owned()))
        );
    }

    #[test]
    fn test_pattern_with_a_character_this_glob_does_not_read_is_an_error() {
        // 黙って文字どおりに読むと、宣言したのに当たらない形で現れる
        assert_eq!(
            "src/{billing,invoice}/**".parse::<DomainPattern>(),
            Err(DomainPatternError::UnsupportedCharacter {
                pattern: "src/{billing,invoice}/**".to_owned(),
                character: '{',
            })
        );
    }
}
