#!/usr/bin/env bash
#
# jdtls（m2e）が pom.xml の取り込みに使う Maven のプラグインを、実サーバのテストの前に
# ~/.m2 へ取り切る。3 回試しても取り込めなければ落とす。
#
# 使い方: bash harness/ci/warm-jdtls-maven.sh
#
# Why: キャッシュが空のまま Maven Central に届かないと、取り込みが失敗して hover が空になり、
# tests/java_lsp.rs がコードと関係なく落ちる。失敗は `*.lastUpdated` に残るので、
# 1 本目で届かなければ、回線が戻っても残りのテストが全部落ちる。
#
# Why not（`mvn` で取る）: m2e は同梱の Maven の既定の版のプラグインを使う。ランナーの mvn とは
# 版が違うことがあり、別の版を温めても jdtls はまた取りに行く。
#
# Why not（LSP のテスト全体を試し直す）: dryguard 自身の不安定さまで隠れる。試し直すのは
# この段だけにし、後の `cargo test -- --ignored` は 1 回で判定する。
set -uo pipefail

cd "$(dirname "$0")/../.."

readonly ATTEMPTS=3
# 取れているときの 1 本は 20 秒前後。届かないと m2e は約 5 分待つので、その前に切って試し直す。
readonly LIMIT_SECONDS=120
readonly PROBE=test_jdtls_methods_of_the_same_type_are_unifiable

# 時間切れにビルドを含めない。
cargo test --test java_lsp --no-run || exit 1

for attempt in $(seq "$ATTEMPTS"); do
  output="$(timeout "$LIMIT_SECONDS" cargo test --test java_lsp -- --ignored --exact "$PROBE" 2>&1)"
  status=$?
  printf '%s\n' "$output"

  # テストの名前が変わると 0 本で成功し、何も温めないまま通る。
  if [ "$status" -eq 0 ] && ! grep -q '^test result: ok\. 1 passed' <<<"$output"; then
    echo "::error::${PROBE} が tests/java_lsp.rs に無い。harness/ci/warm-jdtls-maven.sh の PROBE を直す"
    exit 1
  fi
  [ "$status" -eq 0 ] && exit 0

  echo "::warning::jdtls の取り込みの確かめが失敗した（${attempt}/${ATTEMPTS} 回目、終了コード ${status}）"
  # 失敗の印だけを消す。取れた分は次の試行で使う。
  if [ -d "$HOME/.m2/repository" ]; then
    find "$HOME/.m2/repository" \( -name '*.lastUpdated' -o -name 'm2e-lastUpdated.properties' \) -delete
  fi
done

echo "::error::jdtls が ${ATTEMPTS} 回とも tests/fixtures/java-lsp を読めなかった。Maven Central に届かないか、${PROBE} が見る処理が壊れている"
exit 1
