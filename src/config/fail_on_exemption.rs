//! `check --fail-on` の終了判定だけから外す、理由付きのペア。

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::line_number::LineNumber;
use crate::location::{Location, LocationParseError};

/// 順序を揃えた開始行の組から理由を引く。同じファイルの組でも行で区別する。
type ReasonsByStartLines = HashMap<[LineNumber; 2], String>;

/// `dryguard.toml` の `[fail_on_exemptions]`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailOnExemptions {
    root: PathBuf,
    names: HashSet<String>,
    by_files: HashMap<PathBuf, HashMap<PathBuf, ReasonsByStartLines>>,
}

impl FailOnExemptions {
    pub(super) fn at(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn insert(&mut self, name: &str, values: &[&str]) -> Result<(), InvalidExemption> {
        let entry = Exemption::from_values(name, values)?;
        if self.names.contains(name) {
            return Err(InvalidExemption::DuplicateName(name.to_owned()));
        }
        let [(left, left_line), (right, right_line)] =
            ordered_positions(entry.locations.each_ref().map(|at| (at.path(), at.line())));
        let Entry::Vacant(slot) = self
            .by_files
            .entry(left.to_owned())
            .or_default()
            .entry(right.to_owned())
            .or_default()
            .entry([left_line, right_line])
        else {
            return Err(InvalidExemption::DuplicatePair(name.to_owned()));
        };
        slot.insert(entry.reason);
        self.names.insert(name.to_owned());
        Ok(())
    }

    /// 除外の宣言がないか。
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// 位置を正規化し、順番に関係なく登録された理由を引く。
    ///
    /// パスを借りたまま引けるので、候補ごとにパスを複製しない。
    /// 位置の一意性は、候補だけでは分からないため呼び出し元で確かめる。
    pub fn reason_for(&self, [left, right]: [&Location; 2]) -> Option<&str> {
        let [(left_path, left_line), (right_path, right_line)] = ordered_positions([
            (relative_path_of(left.path(), &self.root)?, left.line()),
            (relative_path_of(right.path(), &self.root)?, right.line()),
        ]);
        self.by_files
            .get(left_path)?
            .get(right_path)?
            .get(&[left_line, right_line])
            .map(String::as_str)
    }
}

fn ordered_positions(mut positions: [(&Path, LineNumber); 2]) -> [(&Path, LineNumber); 2] {
    positions.sort_unstable();
    positions
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Exemption {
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
            locations,
            reason: reason.to_owned(),
        })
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

fn relative_path_of<'path>(path: &'path Path, root: &Path) -> Option<&'path Path> {
    if path.is_absolute() {
        return path.strip_prefix(root).ok();
    }
    Some(path.strip_prefix(".").unwrap_or(path))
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
