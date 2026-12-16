# .claude/hooks — Claude Code のフック（層 3）

`.claude/settings.json` から配線する。**どれも enforcement として数えない** —
フック自体が読まれない実行環境があり、しかもフェイルオープンかつサイレントなので、
通ったのか検査されなかったのかを区別できない。ゲートは層 2（`harness/githooks/`）と
層 1（`.github/workflows/`）にある。

## 何が走るか

| フック | イベント | すること |
| --- | --- | --- |
| `wire-githooks.sh` | `SessionStart` | `core.hooksPath` を `harness/githooks` へ向ける（`harness/githooks/README.md`「配線 — cargo に `prepare` が無い」） |
| `session-url-notice.sh` | `SessionStart` | このセッションの URL（`https://claude.ai/code/session_<id>`）を組み立ててコンテキストに出す。ブランチが `claude/issue-<N>-...` なら Issue 番号も添える |
| `pre-push-check.sh` | `PreToolUse`（`Bash`） | コマンドに `git push` があれば `harness/githooks/pre-push` を走らせ、落ちたら exit 2 で止める |
| `hook-canary.sh` | `PreToolUse`（`Bash`） | コマンドが `echo hook-canary` そのものなら exit 2 で止める。このセッションでフックが発火しているかを確かめるためだけのもの |
| `pr-body-check.sh` | `PreToolUse`（`mcp__github__create_pull_request`） | 本文に `差分規模:` の宣言の行が無ければ exit 2 で止める。数の突き合わせは層 1（`harness/ci/pr-body-diff.sh`）に任せる |
| `plan-impact-check.sh` | `PreToolUse`（`issue-comment-count-check.sh` と同じ MCP ツール） | 計画の見出しを持つ本文に `影響範囲の出どころ:` の行が無ければ exit 2 で止める。挙げた範囲が足りているかは見ない |
| `plan-completion-check.sh` | `PreToolUse`（`plan-impact-check.sh` と同じ MCP ツール） | 計画の見出しを持つ本文に `完了条件の確かめ方: <コマンド> → <期待する出力>` の行が無い・形が崩れている・どの行も 0 件しか待たないなら exit 2 で止める。条件で足りているかは見ない |
| `issue-comment-count-check.sh` | `PreToolUse`（`mcp__github__add_issue_comment` / `update_issue_comment` / `issue_write`） | 本文に「N 件」「N 箇所」などの数があるのに `数の出どころ:` の行が無ければ exit 2 で止める。数が正しいかは見ない |
| `post-merge-review.sh` | `PostToolUse`（`mcp__github__merge_pull_request` / `Bash`） | PR のマージ（MCP のマージか `gh pr merge`）を検知したら、Issue への追記と `harness/records/pr-<N>.md` の記録を `additionalContext` で促す。止めない |
| `pre-edit-dependencies.sh` | `PreToolUse`（`Edit` / `Write` / `MultiEdit`） | `src/` の Rust ファイルに対して編集後の候補を検査し、逆依存や検査失敗なら exit 2 で書き込みを止める |
| `post-edit-rust.sh` | `PostToolUse`（`Edit` / `Write` / `MultiEdit`） | `.rs` を編集したら、そのクレートに `cargo fmt` をかけ、`cargo clippy` が落ちたら診断を exit 2 で返す |

## `pre-push-check.sh` — 層 2 との違いは発火条件だけ

**検査の本体を二重管理にしない。** 呼ぶのは `harness/githooks/pre-push` そのもので、
fmt / clippy / test の並びを持つのはそこだけ。こちらが足すのは、**Bash のコマンドが
実行される前に**、落ちた検査の出力を Claude に返すことだけ。

**`core.hooksPath` が配線されていても走る。** 同じ push で検査が 2 回走るが、
配線済みなら飛ばす形にすると `git push --no-verify` が素通りする。

**`git push` の見つけ方**（`lib/git-push-command.sh`。区切り方は `lib/command-segments.sh`）:

- 引用符の中身を落としてから `&&` / `||` / `;` / `|` / `&` / 括弧 / 改行で区切り、
  区切った 1 つずつの**先頭**が `git push` かを見る。環境変数の代入と `git` の大域オプション
  （`-C <dir>` / `-c <k=v>` / その他の `-*`）は飛ばす
- **読み損ねた形は「push ではない」側へ倒す。** 取りこぼしても層 2 が push の時点で
  同じ検査を走らせるが、push でないコマンド（`git commit -m "then git push"` など）を
  push と読むと、検査の失敗でそのコマンドまで止めてしまう

**黙って通す条件**: `jq` が無い・入力の JSON が読めない・`CLAUDE_PROJECT_DIR` が
git の作業ツリーでない。`cargo` が無い環境は `harness/githooks/pre-push` 自身が通す。

**タイムアウトは 600 秒**（`.claude/settings.json`）。`cargo test` がビルドから始まると
長くかかるので、既定に頼らず明示する。超えたときはフェイルオープンで通る。

## `pre-edit-dependencies.sh` — 編集前に依存方向を検査する

編集候補だけを [本体と共通の検査](../../harness/architecture/src/lib.rs) に渡す。
本体をコンパイルせずに検査するので、既存の違反を解消する編集もできる。
検査には Cargo と jq が必要。jq が無いときは python3 で対象を判定し、対象ファイルだけを止める。
どちらも無いときは警告して通す。タイムアウトや Bash 経由の編集などで事前検査が走らない場合も、
Git の pre-commit で index を、pre-push と CI でクレート全体を検査する。

## `post-edit-rust.sh` — 編集後の整形と診断

**ゲートではない。** 発火しない環境では即時性だけが失われ、同じ検査は
`pre-push-check.sh` / 層 2 / 層 1 が拾う。exit 2 は診断を Claude に返すだけで、
**編集は取り消されない**。

- **検査するのは、編集したファイルから上へ最も近い `Cargo.toml` のクレート。**
  `harness/phase0/chunk-unit-probe/` は別のクレートで、根で走らせるとそのファイルを
  fmt も clippy も見ない
- **`rustfmt <file>` ではなく `cargo fmt`**。版（edition）を `Cargo.toml` と二重に持たない。
  CI が fmt を無条件に通しているので、編集していないファイルは実質変わらない
- **fmt が落ちたら clippy は走らせない。** fmt が落ちるのは構文が壊れているときで、
  clippy は同じエラーを重ねて出すだけ
- clippy の引数は層 1 / 層 2 と同じ `--all-targets -- -D warnings`

**黙って通す条件**: `jq` か `cargo` が無い・`file_path` が無い / `.rs` でない / 存在しない・
上へ辿っても `Cargo.toml` が無い。

**タイムアウトは 300 秒**（`.claude/settings.json`）。clippy がビルドから始まると長くかかる。

**移植元は読んでいない。** Issue #48 は d-market-rust `rust-hooks-plugin` の
`format-and-lint.sh` を移植元に挙げたが、実装したセッションからは読めなかったため新規に書いた。
プラグインを有効化しない理由（スキルゲートが一緒に入る）は Issue #59 / #48。

## `hook-canary.sh` — 発火しているかを確かめる

push の前に `echo hook-canary` を 1 度実行する。**止められれば**このセッションでフックが
発火しており、**通ってしまえば**発火していない（PR 本文と `harness/records/` の記録に残す）。
層 3 の不発はフェイルオープンかつサイレントなので、これが無いと通ったのか検査されなかったのかを
区別できない。

**止めるのは害の無いコマンド 1 つだけで、ゲートではない。** 検出が失敗しても
ガードは破れない（ゲートは層 2 と層 1 にある）。

- **判定も出力も bash の組み込みだけで行う。** `PreToolUse` は exit 2 以外の異常終了を
  素通りさせるので、`jq` が無くて exit 127 で落ちると、配線が読まれていないのと同じ見え方になる。
  stdin の JSON を正規表現で読み、`command` の値が `echo hook-canary` そのもののときだけ当てる
- **`jq` が在っても `jq` では読まない。** 環境によって判定の経路が変わると、同じ入力で答えが割れうる
- **止めたとき、他のフックが使う `jq` / `cargo` が無ければその名前も出す。** 発火していても、
  それらが欠けていれば一部のフックは黙って素通りする。`python3` は jq があれば不要なので検査しない
- **止め方は exit 2 と stderr。** stdout に `permissionDecision` の JSON を出す形は、
  組み立てを誤ると非ブロック扱いで黙って通る

**`echo hook-canary` が通っても、セッションの起動時点で配線されていたとは限らない。**
`.claude/settings.json` はセッションの起動時に読まれるので、配線より前のブランチから
起動したセッションでは通って当たり前（`AGENTS.md`「実装を始める前に」）。

## `session-url-notice.sh` — URL はセッションの中からしか作れない

`AGENTS.md`「Issue に紐づいて起動したら、セッションの URL を Issue に残す」の材料。
見たいのは GitHub のコメントでリポジトリに痕跡が残らないので、層 2・層 1 へは上げられない。

- **ID は `CLAUDE_CODE_REMOTE_SESSION_ID`（`cse_<id>`）の接頭辞を `session_` に替えたもの。**
  stdin の `session_id` と `CLAUDE_CODE_SESSION_ID` はローカルの UUID で URL の ID とは別物
- **組み立てられないときは黙らず、組み立てられないと出す。** 環境変数が無い（ローカルの CLI）・
  `cse_<英数字>` の形でない、のどちらも。黙ると不発と区別できず、URL を推測で書く余地が残る
- **Issue 番号はブランチ名だけから読む。** `claude/issue-<N>` の後ろが `-` か終わりのときだけ。
  トリガーが渡す Issue はフックからは見えない
- **判定も出力も bash の組み込みで行う。** 外部コマンドはブランチ名を読む `git` だけで、
  無ければ Issue 番号を添えないだけ（URL は出す）。`jq` で `additionalContext` を組む形にしないのは、
  素の stdout でも SessionStart ではコンテキストに入り、`jq` が無い環境で黙って不発になる経路を作らないため
- **終了コードは常に 0。** セッションの開始を止める理由は無い

**移植元は読んでいない。** Issue #51 は design-composer の `session-url-notice.sh` を参照に挙げたが、
実装したセッションからは読めなかったため新規に書いた。

## `plan-impact-check.sh` — 計画のコメントに、影響範囲を grep した行を求める

`plan` の分類で最も多いのは、計画が**変更が及ぶ既存のもの**（文書・既存テスト・コメント）を
挙げ漏れた形で、`implementation-flow` の「3. 計画」と `plan-review.md` の「影響範囲」（層 4）に
観点が在っても再発している（pr-411・pr-431・pr-436・pr-437・pr-460・pr-467 が同じ形）。

- **止めるのは、計画の見出し（行頭の `#` と「計画」を含む行）を持つ本文に
  `影響範囲の出どころ:` の行が無いとき。** 行の中身は grep したコマンドと出力、または
  `なし（理由）`。**`なし` でない行は、grep の対象に `README.md` `AGENTS.md` `docs` `rules` `src` `tests`
  がすべて入っていなければ止める**（pr-480〜pr-494 の `plan` で、AGENTS.md・docs・rules・doc コメントの
  列挙漏れが再発したため、行の有無だけだった検査を広げた）。出力が足りているかは見ない
- **grep のコマンドに言い回しを 2 つ以上並べていなければ止める**（`a|b` か `-e a -e b`。
  pr-494 指摘 5 / 6・pr-502 指摘 22・pr-505 指摘 2 は、grep した語に当たらない言い回しの
  箇所が漏れた）。語が足りているかは見ない。`→` より後ろの出力の縦線は数えない
- **本文中の「計画」という語には反応しない。** 判断の履歴のコメントまで止めると、
  出どころの行が儀式になる
- 同じ PreToolUse の matcher（Issue コメント・Issue の本文を書く MCP ツール）に、
  `issue-comment-count-check.sh` と並べて配線してある

## `plan-completion-check.sh` — 計画のコメントに、完了条件のコマンドと期待する出力を求める

`plan-completion-criterion` は、計画の完了条件が**機械的に確かめられる形になっていない**形で、
`implementation-flow` の「3. 計画」と `plan-review.md` の「入力の網羅」（層 4）に観点が在っても、
計画の検証で毎回直している（pr-497 指摘 4・pr-505 指摘 6・pr-512 指摘 4・pr-519 指摘 7・
pr-537 指摘 1・pr-502 指摘 24）。

- **止めるのは、計画の見出しを持つ本文に `完了条件の確かめ方:` の行が無いとき。**
  見出しの読み方は `plan-impact-check.sh` と同じ。機械的に確かめる条件が無ければ `なし（理由）`
- **行の中身が `<コマンド> → <期待する出力>` の形でなければ止める**（矢印が無い・どちらかが空）。
  「数回」「通る」のように、何が出れば完了かを言えない条件を投稿の前に書き直させる
- **どの行も 0 件（`0 件` / `出力なし` / `空`）しか待たなければ止める。** 旧い綴りを行ごと消しても
  通るので、新しい綴り・テストが在ることを数える行を 1 つ求める。どの行が対かは見ない
- **条件で足りているかは見ない。** 突き合わせの向き・入れ子・閉じた語彙への追加を拾えるか
  （pr-552 指摘 1 / 6 / 8）、grep のパターンが新しく書く綴りに当たらないか（pr-558 指摘 5）は、
  `plan-review.md` の観点が持つ

**黙って通す条件**: `jq` が無い・入力の JSON が読めない・本文が空。

## `issue-comment-count-check.sh` — Issue コメントの数に、立ち止まる一度を挟む

層 1 が突き合わせるのは PR 本文の差分規模だけで、Issue コメントに書いた「N 件」「N 箇所」は
どの層も見ない。`unverified-claim` が `implementation-flow` の「7. PR」に観点を足した
（層 4）後も、Issue コメントの数で再発している（pr-411 指摘 7・pr-421 指摘 2・pr-431 指摘 14・
pr-444 指摘 1・pr-453 指摘 8・pr-437 指摘 15）。

- **止めるのは、数と単位が隣り合う本文に `数の出どころ:` の行が無いとき。** 行の中身は
  走らせたコマンドと出力、または `未確認`。正しさは見ない（見られるのは層 1 に上げられる
  PR 本文の差分規模だけ）。確かめていないものを確かめたように書かないための一拍
- **単位の付かない番号（`#403`・日付・版）は数の主張に読まない。** 読むと毎回止まり、
  出どころの行が儀式になる
- **コミット本文は見ない。** `git commit` は Bash のコマンドで、本文を取り出す読み方が
  `pre-push-check.sh` の `git push` の見つけ方と同じ重さになる。別の回で見る

**黙って通す条件**: `jq` が無い・入力の JSON が読めない・本文が空。

## `post-merge-review.sh` — マージ後の振り返りへの入口

マージを検知したら、関連 Issue への追記と `harness/records/pr-<N>.md` の記録
（`harness-record` スキル・`harness/records/README.md`）を促す。

- **止めない。** `additionalContext` を返すだけで、終了コードは常に 0。マージは人の判断で
  行われるので、記録が無いことを理由に止めても記録の質は上がらない
- **検知するのは `mcp__github__merge_pull_request` と `gh pr merge` だけ。** 素の `git merge` は
  ベースブランチの取り込みで日常的に走るので見ない。**`--auto` / `--disable-auto` 付きの
  `gh pr merge` も見ない** — auto-merge を予約・解除するだけで、マージはその場では起きない
  （`mcp__github__enable_pr_auto_merge` を配線しないのと同じ扱い）
- **`gh pr merge` の見つけ方は `git push` と同じ。** 引用符の中身を落として区切った 1 つずつの
  先頭を見る（`lib/command-segments.sh` を `lib/git-push-command.sh` と共有する）。
  読み損ねた形は「マージではない」側へ倒す — 取りこぼしても促しが出ないだけだが、
  マージでないコマンドをマージと読むと、まだ続いている PR の記録を書き始めさせてしまう
- **PR の番号が読めなくても促す。** ブランチ名で指定した `gh pr merge` も振り返りの対象で、
  番号は PR から引き直せる。その場合は「番号を読めなかった」と出す
- **マージの成否は見ない。** MCP / `gh` の応答の形を持ち込まないため、文言を
  「マージが成功していれば」に留める

**黙って通す条件**: `jq` が無い・入力の JSON が読めない。Bash の `command` はエスケープを含む
JSON の文字列なので、`hook-canary.sh` のように組み込みの正規表現では読まない。`jq` の欠けは
`hook-canary.sh` が報告する。

**移植元は読んでいない。** Issue #52 は design-composer の `post-merge-review.sh` を参照に挙げたが、
実装したセッションからは読めなかったため新規に書いた。

## 強制力の序列

`AGENTS.md`「強制力の序列」が持つ。

## テスト

```bash
bash .claude/hooks/pre-push-check-test.sh
bash harness/architecture/hooks-test.sh
bash .claude/hooks/post-edit-rust-test.sh
bash .claude/hooks/hook-canary-test.sh
bash .claude/hooks/session-url-notice-test.sh
bash .claude/hooks/post-merge-review-test.sh
bash .claude/hooks/pr-body-check-test.sh
bash .claude/hooks/issue-comment-count-check-test.sh
bash .claude/hooks/plan-impact-check-test.sh
bash .claude/hooks/plan-completion-check-test.sh
```

CI（`.github/workflows/rust.yml` の `claude-hooks`）でも走る。
