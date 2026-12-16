use std::path::Path;

fn main() -> std::io::Result<()> {
    // ファイルの追加も含めて、cargo clippy / check / build に同じ境界を適用する。
    println!("cargo::rerun-if-changed=src");
    dryguard_architecture::check_directory(Path::new("src"))
}
