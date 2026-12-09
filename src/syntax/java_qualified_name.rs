//! jdtls が型名の位置の hover に返す完全修飾名を読む。
//!
//! jdtls 1.63.0 は JDK の型（`List` / `String`）の位置の definition に空を返すが、同じ位置の
//! hover には `java.util.Map<String, Total>` の形で完全修飾名を返す（#517 で実測）。
//! 宣言の場所の代わりに、この名前で型を同定する。
//!
//! **LSP を知らない。** 綴りを受け取って名前を返すだけなので、`semantics` へ依存しない
//! （`rules/architecture.md`「依存方向のルール」）。

/// 型名の区切り。
const SEGMENT_SEPARATOR: char = '.';

/// 型引数の始まりと終わり。
const TYPE_ARGUMENTS_START: char = '<';
const TYPE_ARGUMENTS_END: char = '>';

/// 完全修飾名に要る区切りの数の下限。パッケージ 1 つと型の名前。
///
/// **単純名を名前に数えない。** 型変数・パッケージの無い型・解決できなかった型は単純名で
/// 返りうる。単純名どうしは別の型でも同じ綴りになるので、同定に使うと偽陽性になる。
const MINIMUM_SEGMENT_COUNT: usize = 2;

/// jdtls の hover が返した、型の完全修飾名（`java.util.Map.Entry`）。型引数は持たない。
///
/// **作れた時点で、ソースに書かれた型名の区切りの並びが末尾に一致している。** `Map.Entry` の
/// `Map` の位置を尋ねると `java.util.Map` が返るので、末尾を確かめずに受けると別の型と同定する。
///
/// **Why not（末尾の 1 区切りだけを照合する）**: `Map.Entry` と書いた型を `java.util.Foo.Entry` と、
/// `java.util.List` と書いた型を `java.awt.List` と同定しうる。書いた区切りは全部照合できる。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct JavaQualifiedTypeName(String);

impl JavaQualifiedTypeName {
    /// 型名の位置の hover の綴りと、ソースに書かれたその型名から作る。
    ///
    /// `written` はソースに書かれた綴り（`Map.Entry` / `java.util.List`）。
    ///
    /// 綴りが `<区切りの名前>` か `<区切りの名前><型引数>` の形でない、区切りが 2 つに届かない、
    /// 区切りが Java の識別子でない、末尾の区切りの並びが `written` の区切りの並びと違うときは `None`。
    pub(crate) fn from_hover(hover: &str, written: &str) -> Option<Self> {
        let hover = hover.trim();
        let name = match hover.split_once(TYPE_ARGUMENTS_START) {
            Some((name, _)) if hover.ends_with(TYPE_ARGUMENTS_END) => name,
            Some(_) => return None,
            None => hover,
        };

        let segments = name.split(SEGMENT_SEPARATOR).collect::<Vec<_>>();
        let qualified = segments.len() >= MINIMUM_SEGMENT_COUNT;
        if !qualified || !segments.iter().all(|segment| is_identifier(segment)) {
            return None;
        }
        let written_segments = written.split(SEGMENT_SEPARATOR).collect::<Vec<_>>();
        if !segments.ends_with(&written_segments) {
            return None;
        }
        Some(Self(name.to_owned()))
    }
}

/// Java の識別子か。先頭は数字でない。
///
/// **Why（`char::is_alphanumeric` で見る）**: Java の識別子は Unicode の文字を含められる。
/// ASCII だけで見ると、利用者のパッケージ名が漢字のときに同定できない（偽陰性側なので害は小さい）。
fn is_identifier(segment: &str) -> bool {
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let identifier_char = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let starts_well = identifier_char(first) && !first.is_ascii_digit();
    starts_well && chars.all(identifier_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qualified(hover: &str, written: &str) -> Option<String> {
        JavaQualifiedTypeName::from_hover(hover, written).map(|name| name.0)
    }

    #[test]
    fn test_from_hover_reads_a_name_without_type_arguments() {
        assert_eq!(
            qualified("java.lang.String", "String"),
            Some("java.lang.String".to_owned())
        );
    }

    #[test]
    fn test_from_hover_drops_the_type_arguments() {
        assert_eq!(
            qualified("java.util.Map<String, Total>", "Map"),
            Some("java.util.Map".to_owned())
        );
    }

    #[test]
    fn test_from_hover_reads_a_nested_type_written_with_its_outer_type() {
        assert_eq!(
            qualified("java.util.Map.Entry<String, Integer>", "Map.Entry"),
            Some("java.util.Map.Entry".to_owned())
        );
    }

    #[test]
    fn test_from_hover_reads_a_type_written_with_its_package() {
        assert_eq!(
            qualified("java.util.List<String>", "java.util.List"),
            Some("java.util.List".to_owned())
        );
    }

    #[test]
    fn test_from_hover_rejects_a_name_ending_in_another_type() {
        // `Map.Entry` の `Map` の位置を尋ねると `java.util.Map` が返る。末尾で見ないと
        // `Map.Entry` を `Map` と同定する
        assert_eq!(qualified("java.util.Map", "Map.Entry"), None);
    }

    #[test]
    fn test_from_hover_rejects_a_nested_type_inside_another_outer_type() {
        // 末尾の 1 区切りだけを見ると、`Map.Entry` と書いた型を別の型の `Entry` と同定する
        assert_eq!(qualified("java.util.Foo.Entry", "Map.Entry"), None);
    }

    #[test]
    fn test_from_hover_rejects_a_name_from_another_package() {
        assert_eq!(qualified("java.awt.List", "java.util.List"), None);
    }

    #[test]
    fn test_from_hover_rejects_a_name_without_a_package() {
        // 型変数・パッケージの無い型は単純名で返る。単純名どうしは別の型でも同じ綴りになる
        assert_eq!(qualified("T", "T"), None);
    }

    #[test]
    fn test_from_hover_rejects_a_package_name() {
        // `java.util.List` の `java` の位置を尋ねると、パッケージの名前だけが返る
        assert_eq!(qualified("java", "java.util.List"), None);
    }

    #[test]
    fn test_from_hover_rejects_a_method_signature() {
        assert_eq!(
            qualified("int shop.Total.total(List<Integer> items)", "Total"),
            None
        );
    }

    #[test]
    fn test_from_hover_rejects_unclosed_type_arguments() {
        assert_eq!(qualified("java.util.List<String", "List"), None);
    }

    #[test]
    fn test_from_hover_rejects_text_after_the_type_arguments() {
        assert_eq!(qualified("java.util.List<String> items", "List"), None);
    }

    #[test]
    fn test_from_hover_rejects_an_empty_segment() {
        assert_eq!(qualified("java..List", "List"), None);
    }

    #[test]
    fn test_from_hover_rejects_a_segment_starting_with_a_digit() {
        assert_eq!(qualified("java.1util.List", "List"), None);
    }
}
