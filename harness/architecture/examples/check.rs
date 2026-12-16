//! 編集直前の候補か、ステージしたファイルだけを検査する。本体がビルドできない間も使う。
use dryguard_architecture::check_source;
use std::io::{self, Read};
use std::path::Path;

fn main() -> io::Result<()> {
    let file = std::env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::other("src/ 内のファイル名が必要です"))?;
    let path = Path::new(&file)
        .strip_prefix("src")
        .map_err(io::Error::other)?;
    let mut source = String::new();
    io::stdin().read_to_string(&mut source)?;
    check_source(path, &source)
}
