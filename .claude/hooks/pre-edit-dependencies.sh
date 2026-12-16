#!/usr/bin/env bash
# PreToolUse は書き込み前に候補を組み立てる。PostToolUse では編集を取り消せない。
set -uo pipefail

check_edit() {
  local payload file root
  payload="$(cat)" || return 1
  file="$(jq -r '.tool_input.file_path // empty' <<<"$payload")" || return 1
  [[ "$file" == *.rs ]] || return 0
  root="$(cd "${CLAUDE_PROJECT_DIR:-.}" && pwd -P)" || return 1
  cd "$root" || return 1
  case "$file" in
    /*) ;;
    *) file="$root/$file" ;;
  esac
  # 新規ファイルは親ディレクトリがまだ無いこともある。
  file="$(jq -nr --arg path "$file" '
    reduce ($path | split("/")[]) as $p ([];
      if $p == ".." then .[:-1] elif ($p == "" or $p == ".") then . else . + [$p] end)
    | join("/")')" || return 1
  file="/$file"
  [[ "$file" == "$root"/src/* ]] || return 0
  local original=/dev/null
  if [[ -f "$file" ]]; then original="$file"; fi
  jq -ejr --rawfile original "$original" '
    def apply($edit):
      $edit.old_string as $old |
      if $old == "" then $edit.new_string
      else split($old) as $parts |
        if ($parts | length) < 2 then error("編集対象の文字列が見つかりません")
        elif $edit.replace_all then $parts | join($edit.new_string)
        else $parts[0] + $edit.new_string + ($parts[1:] | join($old)) end
      end;
    .tool_input as $input |
    if .tool_name == "Write" then $input.content
    else reduce (($input.edits // [$input])[]) as $edit ($original; apply($edit)) end
  ' <<<"$payload" | cargo run --locked --quiet -p dryguard-architecture --example check -- "${file#"$root"/}"
}

if ! check_edit; then
  echo "pre-edit-dependencies: 依存検査を通らなかったため編集を止めました" >&2
  exit 2
fi
