#!/usr/bin/env bash
# 本体の作業ツリーと index は触らず、同じ検査コマンドを小さなクレートで動かす。
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
root="$PWD"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
mkdir -p "$tmp/harness" "$tmp/src"
cp -R harness/architecture "$tmp/harness/"
cp Cargo.toml Cargo.lock build.rs "$tmp/"
cd "$tmp"
git init -q
export CLAUDE_PROJECT_DIR="$PWD"
hook="$root/.claude/hooks/pre-edit-dependencies.sh"
staged="$root/harness/githooks/check-dependencies"

mkdir no-jq
ln -s "$(command -v python3)" no-jq/python3
PATH="$PWD/no-jq" "$BASH" "$hook" <<'JSON'
{"tool_name":"Write","tool_input":{"file_path":"README.md","content":"src/syntax.rs"}}
JSON
status=0
PATH="$PWD/no-jq" "$BASH" "$hook" 2>output <<'JSON' || status=$?
{"tool_name":"Write","tool_input":{"file_path":"./src/syntax.rs","content":""}}
JSON
test "$status" = 2
grep -q 'jq が必要' output

# 逆依存を消すとビルド可能。逆依存も Rust の型としては正しいので、判定理由を確かめる。
printf 'pub mod syntax;\npub mod semantics;\n' > src/lib.rs
echo 'pub struct Item;' > src/semantics.rs
good='pub struct Item;'
bad='pub use crate::semantics::Item;'
printf '// 日本語\n%s\n' "$good" > src/syntax.rs
cargo clippy --locked --all-targets -- -D warnings

reject() {
  local status=0
  "$@" > "$tmp/output" 2>&1 || status=$?
  if [[ "$status" == 0 ]] || ! grep -q 'syntax -> semantics' "$tmp/output"; then
    cat "$tmp/output" >&2
    echo "依存違反を検出できませんでした: $*" >&2
    exit 1
  fi
  if [[ "$*" == *pre-edit-dependencies.sh* && "$status" != 2 ]]; then
    echo "編集を止めるには exit 2 が必要です" >&2
    exit 1
  fi
}

reject bash "$hook" <<'JSON'
{"tool_name":"Edit","tool_input":{"file_path":"src/syntax.rs","old_string":"pub struct Item;","new_string":"pub use crate::semantics::Item;"}}
JSON
reject bash "$hook" <<'JSON'
{"tool_name":"Write","tool_input":{"file_path":"src/syntax/new.rs","content":"use crate::{semantics::Item};"}}
JSON
reject bash "$hook" <<'JSON'
{"tool_name":"MultiEdit","tool_input":{"file_path":"src/syntax.rs","edits":[{"old_string":"struct Item","new_string":"use crate::syntax::Item"},{"old_string":"syntax","new_string":"semantics"}]}}
JSON
bash "$hook" <<'JSON'
{"tool_name":"Write","tool_input":{"file_path":"src/syntax.rs","content":"// use crate::semantics::Item;"}}
JSON

git add src
echo "$bad" > src/syntax.rs
bash "$staged"
reject cargo clippy --locked --all-targets -- -D warnings
# 本体が違反中でも、それを取り除く編集を受け付ける。
bash "$hook" <<'JSON'
{"tool_name":"Edit","tool_input":{"file_path":"src/syntax.rs","old_string":"use crate::semantics::Item","new_string":"struct Item"}}
JSON
git add src/syntax.rs
echo "$good" > src/syntax.rs
reject bash "$staged"
cargo clippy --locked --all-targets -- -D warnings
echo "編集前・index・cargo clippy の検証に成功"
