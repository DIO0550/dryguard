//! `check --fail-on` の終了判定だけから外す、理由付きのペア。

use std::fmt;
use std::path::{Path, PathBuf};

use crate::location::{Location, LocationParseError};

/// `dryguard.toml` の `[fail_on_exemptions]`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailOnExemptions {
    root: PathBuf,
    entries: Vec<Exemption>,
}

impl FailOnExemptions {
    pub(super) fn at(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            entries: Vec::new(),
        }
    }

    pub(super) fn insert(&mut self, name: &str, values: &[&str]) -> Result<(), InvalidExemption> {
        let entry = Exemption::from_values(name, values)?;
        if self.entries.iter().any(|other| other.name == entry.name) {
            return Err(InvalidExemption::DuplicateName(entry.name));
        }
        if self
            .entries
            .iter()
            .any(|other| other.matches([&entry.locations[0], &entry.locations[1]], &self.root))
        {
            return Err(InvalidExemption::DuplicatePair(entry.name));
        }
        self.entries.push(entry);
        Ok(())
    }

    /// 除外の宣言が無いか。無ければ候補ペアを数え直す必要はない。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 各候補ペアに、宣言と照合した結果を同じ順で返す。
    ///
    /// 出力の `file:line` は列を持たない。同じ位置の組が複数あれば、どれを除外
    /// したかったかを特定できないので、どれにも理由を当てない。
    pub fn matches_for<'a, 'b>(
        &'a self,
        pairs: impl IntoIterator<Item = [&'b Location; 2]>,
    ) -> Vec<ExemptionMatch<'a>> {
        let mut counts = vec![0_usize; self.entries.len()];
        let matched: Vec<_> = pairs
            .into_iter()
            .map(|pair| {
                let index = self
                    .entries
                    .iter()
                    .position(|entry| entry.matches(pair, &self.root));
                if let Some(index) = index {
                    counts[index] += 1;
                }
                index
            })
            .collect();

        matched
            .into_iter()
            .map(|index| match index {
                None => ExemptionMatch::Unlisted,
                Some(index) if counts[index] == 1 => {
                    ExemptionMatch::Unique(&self.entries[index].reason)
                }
                Some(_) => ExemptionMatch::Ambiguous,
            })
            .collect()
    }
}

/// ペアの位置と除外宣言の対応。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExemptionMatch<'a> {
    /// 宣言されていない。
    Unlisted,
    /// 宣言されたペアが一意に見つかった。値は除外の理由。
    Unique(&'a str),
    /// 同じ宣言に複数の候補ペアが当たるため、除外できない。
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Exemption {
    name: String,
    locations: [Location; 2],
    reason: String,
}

impl Exemption {
    fn from_values(name: &str, values: &[&str]) -> Result<Self, InvalidExemption> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(InvalidExemption::InvalidName(name.to_owned()));
        }
        let [left, right, reason] = values else {
            return Err(InvalidExemption::WrongFields);
        };
        let locations = [relative_location_of(left)?, relative_location_of(right)?];
        if locations[0] == locations[1] {
            return Err(InvalidExemption::SameLocation);
        }
        let reason = reason.trim();
        if reason.is_empty() || reason.contains('\\') || reason.chars().any(char::is_control) {
            return Err(InvalidExemption::InvalidReason);
        }
        Ok(Self {
            name: name.to_owned(),
            locations,
            reason: reason.to_owned(),
        })
    }

    fn matches(&self, [left, right]: [&Location; 2], root: &Path) -> bool {
        let [a, b] = &self.locations;
        (same_location(a, left, root) && same_location(b, right, root))
            || (same_location(a, right, root) && same_location(b, left, root))
    }
}

fn relative_location_of(text: &str) -> Result<Location, InvalidExemption> {
    let location: Location = text
        .parse()
        .map_err(|cause| InvalidExemption::InvalidLocation {
            text: text.to_owned(),
            cause,
        })?;
    let path = location.path().as_os_str().to_string_lossy();
    if path.contains(['\\', ':', '*', '?'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(InvalidExemption::NotRelativePath(text.to_owned()));
    }
    Ok(location)
}

fn same_location(expected: &Location, observed: &Location, root: &Path) -> bool {
    let path = observed.path();
    let relative = if path.is_absolute() {
        let Ok(relative) = path.strip_prefix(root) else {
            return false;
        };
        relative
    } else {
        path.strip_prefix(".").unwrap_or(path)
    };
    expected.line() == observed.line() && expected.path() == relative
}

/// 除外宣言として読めなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub enum InvalidExemption {
    /// 裸の名前として読めない。
    InvalidName(String),
    /// 両側の位置と理由の組になっていない。
    WrongFields,
    /// `file:line` として読めない。
    InvalidLocation {
        /// 書かれていた位置。
        text: String,
        /// 位置が読めなかった理由。
        cause: LocationParseError,
    },
    /// 相対パスの許容する綴りではない。
    NotRelativePath(String),
    /// ペアの両側が同じ位置。
    SameLocation,
    /// 理由が空、または対応しない文字を含む。
    InvalidReason,
    /// 同じ名前の宣言がある。
    DuplicateName(String),
    /// 同じ位置の組を宣言済み。左右の順は問わない。
    DuplicatePair(String),
}

impl fmt::Display for InvalidExemption {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => {
                write!(formatter, "除外名に使えるのは英数字・_・- だけです: {name}")
            }
            Self::WrongFields => write!(formatter, "除外には両側の file:line と理由が必要です"),
            Self::InvalidLocation { text, cause } => {
                write!(formatter, "除外の位置を読めません: {text}: {cause}")
            }
            Self::NotRelativePath(text) => write!(
                formatter,
                "除外の位置は / 区切りの相対パスで指定してください（glob 不可）: {text}"
            ),
            Self::SameLocation => write!(formatter, "除外の両側に同じ位置を指定できません"),
            Self::InvalidReason => write!(
                formatter,
                "除外にはエスケープや制御文字を含まない空でない理由が必要です"
            ),
            Self::DuplicateName(name) => write!(formatter, "同じ除外名が 2 回あります: {name}"),
            Self::DuplicatePair(name) => write!(formatter, "同じペアの除外が既にあります: {name}"),
        }
    }
}
