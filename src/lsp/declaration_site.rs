//! typeDefinition / definition の応答から、型が宣言されている場所を取り出す。
//!
//! **2 つの問い合わせで同じ形を使う。** どちらも応答は `GotoDefinitionResponse` で、
//! 読み取った結果の分かれ方（返った / 空 / 読めない / 提供していない）も同じ。
//! 違うのは**どちらを尋ねるか**で、それは言語ごとに `semantics` が決める。
//!
//! **サーバとの往復そのものは `connection` が持つ。** ここにあるのは受け取った応答を
//! こちらが読める形へ直す変換だけなので、サーバを起動せずに確かめられる
//! (rules/tdd.md「`lsp` は『応答を受け取ってから先』を切り出す」)。

use std::path::{Path, PathBuf};

use lsp_types::{GotoDefinitionResponse, Location, LocationLink, Uri};

#[cfg(test)]
use super::uri::PathUriError;
use super::uri::{self, UriPathError};
use crate::source_position::SourcePosition;

/// 型が宣言されている場所。ファイルと、その中の 1 点。
///
/// **位置まで持つ。** 型エイリアスの右辺は、宣言の位置へ hover を送らないと返らない
/// （使用側の位置では `import Amount` としか返らない）。
///
/// パスと URI の両方を持つのは、**開かせるのと尋ね直すのとで要る形が違う**ため。
/// どちらも生成時に同じ応答から作るので、食い違った組は作れない
/// (rules/coding.md「不正な状態を型で表現できなくする」)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarationSite {
    uri: Uri,
    path: PathBuf,
    position: SourcePosition,
}

impl DeclarationSite {
    /// 宣言があるファイルと、その中の 1 点から作る。
    ///
    /// **URI はパスから導く。** 2 つを別々に受け取ると、互いに食い違った組を作れてしまう
    /// (`rules/coding.md`「生成時に検証し、不正な値を存在させない」)。応答から作る側
    /// （[`outcome_of`]）はサーバが返した URI の綴りをそのまま持つので、ここは通らない。
    ///
    /// **本番はここを通らないので、テストのビルドにだけ置く。** 宣言の場所は必ず応答から
    /// 作られるべきもので、組み立てる口を公開 API に残すと**検証を通っていない場所が
    /// 外から作れる**（`rules/architecture.md`「`pub` は最小限にする」）。`pub(crate)` に
    /// するだけでは本番のビルドで `dead_code` になり、それを黙らせるのは
    /// `rules/coding.md`「lint 抑制を足さない」に反する。
    ///
    /// # Errors
    ///
    /// `path` を `file:` URI にできないとき（絶対パスでない・`.` / `..` が残っている・
    /// `file:` URI で表せない前置きを持つ）。
    #[cfg(test)]
    pub(crate) fn new(path: &Path, position: SourcePosition) -> Result<Self, PathUriError> {
        Ok(Self {
            uri: uri::file_uri_of(path)?,
            path: path.to_path_buf(),
            position,
        })
    }

    /// 宣言があるファイル。開かせる相手を決めるのに使う。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 宣言があるファイルの URI。
    pub(super) fn uri(&self) -> &Uri {
        &self.uri
    }

    /// そのファイルの中で、宣言の名前が置かれている位置。
    pub(crate) fn position(&self) -> SourcePosition {
        self.position
    }
}

/// typeDefinition / definition に尋ねた結果。
///
/// **「取れなかった」を 1 つにまとめない。** どれなのかで**利用者が次に試すことが違う**
/// （サーバを替える / そのコードベースの見せ方を直す / dryguard 側の穴）
/// (`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」)。
#[derive(Debug)]
pub enum DeclarationSiteOutcome {
    /// 宣言の場所が返った。
    Answered(DeclarationSite),
    /// サーバはこの位置の宣言を返さなかった。
    ///
    /// **空配列もここに入れる。** 宣言が本当に無いときと、そのファイルをプロジェクトとして
    /// 見ていないときの両方で空が返るので、材料が取れたことにしない。
    NoAnswer,
    /// 宣言は返ったが、パスとして読めない URI だった。
    Unreadable {
        /// 読めなかった理由。どの URI で落ちたかを持つ。
        cause: UriPathError,
    },
    /// サーバがその問い合わせを提供していない。要求は送っていない。
    NotSupported,
    /// 尋ねるたびにサーバが作業を始めるので、答えが落ち着かなかった。
    ///
    /// **途中の答えを採らない。** 読み込みの途中には、まだ見ていない宣言に空が返る
    /// （rust-analyzer は crate graph を作り直している間に std の名前にも空を返しうる）。
    /// [`DeclarationSiteOutcome::NoAnswer`] に畳むと、宣言が無いという答えと区別できない。
    ServerStillWorking,
}

/// 定数の意味を確定するため、複数の宣言候補を選ばずに残す。
pub(crate) enum UniqueDeclarationSiteOutcome {
    Unambiguous(DeclarationSiteOutcome),
    Ambiguous,
}

pub(super) fn unique_outcome_of(answered: &GotoDefinitionResponse) -> UniqueDeclarationSiteOutcome {
    let count = match answered {
        GotoDefinitionResponse::Scalar(_) => 1,
        GotoDefinitionResponse::Array(locations) => locations.len(),
        GotoDefinitionResponse::Link(links) => links.len(),
    };
    if count > 1 {
        return UniqueDeclarationSiteOutcome::Ambiguous;
    }
    UniqueDeclarationSiteOutcome::Unambiguous(outcome_of(answered))
}

/// implementation に尋ねた結果。
///
/// **先頭の 1 件に絞らない。** rust-analyzer は trait の impl ごとに**対象型の範囲**を返し
/// （2026-09-21 版で実測）、どれを選ぶかは対象型と trait 引数を照合する側が決める。
#[derive(Debug, Clone)]
pub enum ImplementationOutcome {
    /// 1 件以上が返った。
    Answered {
        /// パスとして読めた件。
        sites: Vec<DeclarationSite>,
        /// パスとして読めない URI の件があったか。
        ///
        /// **その件だけを落とし、全体を失敗にしない。** std の trait には数百件が返るので、
        /// 1 件のために選べる impl まで捨てない。選べなかったときの理由には残す。
        has_unreadable: bool,
    },
    /// サーバは impl を返さなかった。
    ///
    /// **空配列もここに入れる。** プロジェクトの読み込み前にも空が返るので、
    /// 「impl が無い」という答えにしない（[`DeclarationSiteOutcome::NoAnswer`] と同じ理由）。
    NoAnswer,
    /// サーバが implementation を提供していない。要求は送っていない。
    NotSupported,
    /// 尋ねるたびにサーバが作業を始めるので、答えが落ち着かなかった。
    ///
    /// [`DeclarationSiteOutcome::ServerStillWorking`] と同じ理由で、途中の答えを採らない。
    ServerStillWorking,
}

/// implementation の応答を、読めた件と読めない件があったかに分ける。
pub(super) fn implementation_outcome_of(
    answered: &GotoDefinitionResponse,
) -> ImplementationOutcome {
    let read: Vec<Result<DeclarationSite, UriPathError>> = match answered {
        GotoDefinitionResponse::Scalar(location) => vec![site_of(location)],
        GotoDefinitionResponse::Array(locations) => locations.iter().map(site_of).collect(),
        GotoDefinitionResponse::Link(links) => links.iter().map(site_of_link).collect(),
    };
    if read.is_empty() {
        return ImplementationOutcome::NoAnswer;
    }
    let has_unreadable = read.iter().any(Result::is_err);
    ImplementationOutcome::Answered {
        sites: read.into_iter().filter_map(Result::ok).collect(),
        has_unreadable,
    }
}

/// typeDefinition / definition の応答を、読み取れたかどうかが分かる形にする。
///
/// **返った先頭の 1 件だけを採る。** TypeScript で宣言が複数返るのは同じ名前が複数箇所で
/// 宣言されている場合（`declare` の重ね合わせ）で、そこから 1 つを選ぶ材料はこの層に無い。
/// rust-analyzer の definition は、測った型名・トレイト名・エイリアスのどれにも 1 件だけを
/// 返した（1.94.1 と 2026-09-21 版で実測）。
pub(super) fn outcome_of(answered: &GotoDefinitionResponse) -> DeclarationSiteOutcome {
    let site = match answered {
        GotoDefinitionResponse::Scalar(location) => Some(site_of(location)),
        GotoDefinitionResponse::Array(locations) => locations.first().map(site_of),
        GotoDefinitionResponse::Link(links) => links.first().map(site_of_link),
    };

    match site {
        Some(Ok(site)) => DeclarationSiteOutcome::Answered(site),
        Some(Err(cause)) => DeclarationSiteOutcome::Unreadable { cause },
        None => DeclarationSiteOutcome::NoAnswer,
    }
}

/// 宣言 1 件を、開かせて尋ね直せる場所にする。
///
/// # Errors
///
/// URI をパスとして読めないとき。
fn site_of(location: &Location) -> Result<DeclarationSite, UriPathError> {
    Ok(DeclarationSite {
        uri: location.uri.clone(),
        path: uri::path_of(&location.uri)?,
        position: SourcePosition::from_lsp_position(location.range.start),
    })
}

/// `LocationLink` の形で返った宣言 1 件を、開かせて尋ね直せる場所にする。
///
/// **`target_selection_range` を採る。** `target_range` は宣言の本体まで覆っており、
/// 先頭は `export` や `type` の綴りになる。そこを指して尋ね直しても名前の型は返らない。
///
/// # Errors
///
/// URI をパスとして読めないとき。
fn site_of_link(link: &LocationLink) -> Result<DeclarationSite, UriPathError> {
    Ok(DeclarationSite {
        uri: link.target_uri.clone(),
        path: uri::path_of(&link.target_uri)?,
        position: SourcePosition::from_lsp_position(link.target_selection_range.start),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    use lsp_types::{Position, Range};

    /// サーバが返す形の宣言 1 件。
    fn location(uri: &str, line: u32, character: u32) -> Location {
        Location {
            uri: Uri::from_str(uri).expect("テストが渡す文字列は URI として読める"),
            range: Range::new(
                Position::new(line, character),
                Position::new(line, character + 1),
            ),
        }
    }

    /// 読み取れた宣言の場所。読み取れていなければテストを落とす。
    fn site_of_response(answered: &GotoDefinitionResponse) -> DeclarationSite {
        let outcome = outcome_of(answered);
        let DeclarationSiteOutcome::Answered(site) = outcome else {
            panic!("宣言の場所を読み取れる: {outcome:?}");
        };
        site
    }

    #[test]
    fn test_implementation_outcome_of_several_locations_keeps_every_impl() {
        let locations = vec![
            location("file:///repo/a.rs", 6, 22),
            location("file:///repo/b.rs", 9, 23),
        ];
        let ImplementationOutcome::Answered {
            sites,
            has_unreadable,
        } = implementation_outcome_of(&GotoDefinitionResponse::Array(locations))
        else {
            panic!("impl の場所が返る");
        };
        assert_eq!(
            sites
                .iter()
                .map(|site| (site.path().to_path_buf(), site.position()))
                .collect::<Vec<_>>(),
            vec![
                (
                    PathBuf::from("/repo/a.rs"),
                    SourcePosition::from_lsp_position(lsp_types::Position::new(6, 22))
                ),
                (
                    PathBuf::from("/repo/b.rs"),
                    SourcePosition::from_lsp_position(lsp_types::Position::new(9, 23))
                ),
            ]
        );
        assert!(!has_unreadable);
    }

    #[test]
    fn test_implementation_outcome_drops_only_the_unreadable_location() {
        let locations = vec![
            location("untitled:Untitled-1", 0, 0),
            location("file:///repo/b.rs", 9, 23),
        ];
        let ImplementationOutcome::Answered {
            sites,
            has_unreadable,
        } = implementation_outcome_of(&GotoDefinitionResponse::Array(locations))
        else {
            panic!("読める件は残る");
        };
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].path(), Path::new("/repo/b.rs"));
        assert!(has_unreadable);
    }

    #[test]
    fn test_implementation_outcome_of_no_locations_is_not_an_empty_answer() {
        assert!(matches!(
            implementation_outcome_of(&GotoDefinitionResponse::Array(Vec::new())),
            ImplementationOutcome::NoAnswer
        ));
    }

    #[test]
    fn test_unique_definition_keeps_ambiguous_declarations_without_picking_one() {
        let locations = vec![
            location("file:///repo/a.rs", 0, 0),
            location("file:///repo/b.rs", 0, 0),
        ];
        assert!(matches!(
            unique_outcome_of(&GotoDefinitionResponse::Array(locations)),
            UniqueDeclarationSiteOutcome::Ambiguous
        ));
        let one = GotoDefinitionResponse::Scalar(location("file:///repo/a.rs", 0, 0));
        let UniqueDeclarationSiteOutcome::Unambiguous(DeclarationSiteOutcome::Answered(site)) =
            unique_outcome_of(&one)
        else {
            panic!("一意な宣言が返る");
        };
        assert_eq!(site.path(), Path::new("/repo/a.rs"));
        assert!(matches!(
            unique_outcome_of(&GotoDefinitionResponse::Array(vec![])),
            UniqueDeclarationSiteOutcome::Unambiguous(DeclarationSiteOutcome::NoAnswer)
        ));
    }

    #[test]
    fn test_declaration_site_outcome_of_a_single_location_is_the_file_it_names() {
        let answered =
            GotoDefinitionResponse::Scalar(location("file:///repo/src/billing/money.ts", 0, 12));

        assert_eq!(
            site_of_response(&answered).path(),
            Path::new("/repo/src/billing/money.ts")
        );
    }

    #[test]
    fn test_declaration_site_outcome_of_a_location_keeps_the_position_the_server_named() {
        // 宣言の位置は、そこを指して尋ね直すために持つ。落とすとエイリアスの右辺が取れない
        let answered =
            GotoDefinitionResponse::Scalar(location("file:///repo/src/billing/money.ts", 4, 12));

        let site = site_of_response(&answered);

        assert_eq!(site.position().line().get(), 5);
        assert_eq!(site.position().character(), 12);
    }

    #[test]
    fn test_declaration_site_outcome_of_several_locations_is_the_first_of_them() {
        // 対照として 2 件目を別のファイルにする。畳む先を決めていないと、
        // 同じ入力で別のファイルが返りうる
        let answered = GotoDefinitionResponse::Array(vec![
            location("file:///repo/src/billing/money.ts", 0, 12),
            location("file:///repo/src/report/money.ts", 0, 12),
        ]);

        assert_eq!(
            site_of_response(&answered).path(),
            Path::new("/repo/src/billing/money.ts")
        );
    }

    #[test]
    fn test_declaration_site_outcome_of_a_link_points_at_the_name_not_the_whole_declaration() {
        // `target_range` は `export type Amount = number;` の行頭から始まる。
        // そこを指して尋ね直すと、`export` の綴りの上を指すことになる
        let link = LocationLink {
            origin_selection_range: None,
            target_uri: Uri::from_str("file:///repo/src/billing/money.ts")
                .expect("テストが渡す文字列は URI として読める"),
            target_range: Range::new(Position::new(3, 0), Position::new(3, 28)),
            target_selection_range: Range::new(Position::new(3, 12), Position::new(3, 18)),
        };
        let answered = GotoDefinitionResponse::Link(vec![link]);

        assert_eq!(site_of_response(&answered).position().character(), 12);
    }

    #[test]
    fn test_declaration_site_outcome_of_no_locations_is_not_an_empty_answer() {
        // 空配列は「宣言が無い」と「プロジェクトとして見ていない」の両方で返る。
        // 材料が取れたことにすると、後段は「解決した結果その綴りだった」と読む
        assert!(matches!(
            outcome_of(&GotoDefinitionResponse::Array(Vec::new())),
            DeclarationSiteOutcome::NoAnswer
        ));
    }

    #[test]
    fn test_declaration_site_outcome_of_an_unreadable_uri_is_not_an_absent_answer() {
        // 対照は上のテスト。どちらも「宣言に届かない」だが、直す先が違う
        let answered = GotoDefinitionResponse::Scalar(location("untitled:Untitled-1", 0, 0));

        assert!(matches!(
            outcome_of(&answered),
            DeclarationSiteOutcome::Unreadable { .. }
        ));
    }
}
