# pre-commit / CI に dryguard を組み込む

`DO-NOT-EXTRACT` は「そのペアを共通化しない」という判定です。ゲートで検出されても、
単に警告を消すためにコードを共通化しないでください。まず `--explain` で根拠を確認します。

## dryguard を入れる

### スクリプトで導入する

このリポジトリから OS に合うスクリプトを保存し、内容を確認した上で実行します。
版を省略すると GitHub の最新の安定版を使います。例の `v0.1.0` は公開済みのタグに置き換えてください。
取得できない場合や SHA-256 が一致しない場合は既存の CLI を残して失敗します。

**Linux（glibc）・macOS** では x86_64 と ARM64 に対応します。
Linux では `getconf GNU_LIBC_VERSION` で glibc を確認します。Alpine Linux などの musl 環境や
glibc を確認できない環境では、ダウンロード前に停止します。
`curl`、`tar`、`sha256sum` または `shasum` を用意し、[install.sh](../install.sh) を実行します。

```sh
sh install.sh
export PATH="$HOME/.local/bin:$PATH"
dryguard --version

# 版と配置先を指定する場合
sh install.sh --version v0.1.0 --bin-dir "$HOME/.local/bin"
```

**Windows x64** では PowerShell 7 以降で [install.ps1](../install.ps1) を実行します。

```powershell
./install.ps1
$env:Path = "$HOME\.local\bin;$env:Path"
dryguard --version

# 版と配置先を指定する場合
./install.ps1 -Version v0.1.0 -BinDir "$HOME\.local\bin"
```

どちらも既定ではホームの `.local/bin` に配置し、既存の通常ファイルを置き換えます。
上の PATH 設定は現在のシェルだけに有効です。常用する場合はシェルの設定にも追加してください。
オフラインでは信頼できるディレクトリの `download/vX.Y.Z/`（版を省略する場合は
`latest/download/`）にアーカイブと `.sha256` を置き、その親の配布ルートを
`--release-dir` または `-ReleaseDir` に渡します。言語サーバは別途導入してください。

### 手動で導入する

[GitHub Releases](https://github.com/DIO0550/dryguard/releases) に対象のリリースがある場合は、
OS・CPU に合うアーカイブと同じ名前の `.sha256` を取得します。Linux / macOS は
`dryguard-<target>.tar.gz`、Windows は `dryguard-<target>.zip` です。
ファイルを同じディレクトリに置き、Linux は `sha256sum -c <ファイル>.sha256`、
macOS は `shasum -a 256 -c <ファイル>.sha256` で検証します。
Windows は `Get-FileHash <アーカイブ> -Algorithm SHA256` の値と `.sha256` の先頭の値を比較します。
解凍して `dryguard`（Windows は `dryguard.exe`）を `PATH` 上に置きます。

配布済みリリースが無い場合や、特定のコミットを使う場合は、Rust とネイティブ C コンパイラを
用意します。`DRYGUARD_REV` には、このガイドを含む dryguard のコミットの完全な SHA を設定します。

```sh
cargo install --locked --git https://github.com/DIO0550/dryguard.git --rev "$DRYGUARD_REV"
dryguard --version
```

アーカイブには dryguard の実行ファイルとライセンスを同梱します。解析する言語のサーバは別途必要です。
Rust なら対象リポジトリで `rustup component add rust-analyzer rust-src` を実行し、
`rust-analyzer --version` で起動を確認します。他の言語のサーバ名は [README](../README.md) を参照してください。

## ローカルの pre-commit

対象リポジトリのルートで [pre-commit サンプル](../examples/git-hooks/pre-commit) を使います。
`git rev-parse --git-path hooks/pre-commit` で配置先を確認し、既存フックがなければ
そこへコピーして実行権限を付けます。既存フックがある場合は上書きせず、サンプルの検査を呼び出してください。
ステージ済みファイルを起点にするため、コマンドは `check --diff --staged` を使います。

`--staged` も `dryguard.toml` は作業ツリーから読むので、サンプルは CLI が読む生ファイルを
index の設定と比較します。CRLF と LF の差だけを許し、Git の文字コード変換やフィルタは使いません。内容が異なる場合や、
設定が未追跡、またはシンボリックリンクの場合は検査せずに警告します。
既存の [Stage 2 が作業ツリーを参照する制約](../README.md#差分だけを検査する) も残ります。
部分ステージを使うときの最終結果は CI で確認してください。最初のコミットでは比較先の `HEAD` が
無いため、ローカルでは未完了の警告になります。

## GitHub Actions

[Rust 向けの PR ワークフロー例](../examples/github-actions/dryguard.yml) を
対象リポジトリの `.github/workflows/` へコピーし、Actions 変数 `DRYGUARD_VERSION` に
[公開済みのタグ](https://github.com/DIO0550/dryguard/releases)（形式例 `v0.1.0`）を設定します。
`uses` の SHA は導入処理を固定し、`version` は CLI の版を固定します。
以前の `DRYGUARD_REV` はソースビルド用のコミット SHA なので、タグに置き換えてください。

```yaml
- uses: DIO0550/dryguard@f0f1abaac3cbeb0bf151417418de6ec58e55a8e4 # setup action
  with:
    version: ${{ vars.DRYGUARD_VERSION }}
- run: dryguard --version
```

[Action](../action.yml) は Bash と Python 3.11 以降（`python`）を使います。
配布対象のランナーに対応するアーカイブと `.sha256` を検証し、後続ステップの PATH に
CLI を追加します。未指定・未公開の版や未対応の環境、検証エラーではジョブが失敗します。
初回公開前は上のソースビルド手順を使えます。オフラインでは、信頼できるローカルの
`download/vX.Y.Z/` に両ファイルを用意し、その `download` の親を `release-directory` で指定できます。

GitHub が作った PR のマージ結果と、そのベースのコミットを比較する例です。
Rust 以外に使う場合は、`--lang` と言語サーバの準備を対象に合わせて変更します。
複数言語を `auto` で調べる場合は各言語のサーバを用意します。

| dryguard の終了コード | ローカルフック | CI |
|---|---|---|
| `0` 検査完了・ブロック対象なし | 続行 | 成功 |
| `1` 除外されていない `DO-NOT-EXTRACT` あり | 停止 | 失敗 |
| `2` 設定・git・LSP などで検査が未完了 | 警告して続行 | 失敗 |

フックは上記の `2` だけを警告に変換します。dryguard 自体が PATH に無いなど、
他の異常終了はそのまま失敗にします。

## 既知のペアだけを終了判定から外す

人が根拠を確認し、既知のペアなのでコミットを止めないと判断したときは、
対象リポジトリのルートの `dryguard.toml` に宣言します。

```toml
[fail_on_exemptions]
invoice-and-stock = ["src/billing/discount.rs:18", "src/inventory/reorder.rs:32", "請求と在庫は別ドメインとして保つ"]
```

- 各行は好きな英数字・`_`・`-` の名前と、二つの位置、空でない理由です。位置は
  `check` の出力に出る関数の開始行を、リポジトリルートからの相対パスで書きます。
  `./` は除き、区切りは `/` にします。glob やエスケープには対応していません。
- 左右の順は問いません。他のペアや同じファイルの別の行は除外しません。
  どちらかの開始行が複数の関数を指す場合は、差分に触れた候補が一つだけでも除外しません。
  行がずれた場合も再確認して設定を更新します。
- 効くのは `check --diff --fail-on do-not-extract` の失敗判定だけです。`compare` と
  `scan` には効きません。除外しても text / JSON に判定は残り、適用した理由は stderr に出ます。
  検査自体が完了しなかった場合は、除外対象でも CLI は `2` を返します。

## メンテナ向けの配布

ルートの `Cargo.toml` の `[package].version` を更新し、対応する `Cargo.lock` と一緒に
`main` に取り込みます。たとえば `0.1.0` から `0.1.1` に変更すると、
[リリースワークフロー](../.github/workflows/release.yml) が push 先のコミットに
`v0.1.1` を作り、同じ実行でビルド・検査・公開まで行います。
対象は Linux x86-64 / ARM64、macOS Intel / Apple Silicon、Windows x86-64 です。

- 版はインストーラーに合わせて `X.Y.Z` 形式で指定します。複数コミットをまとめた場合も
  push 前後の版だけを比較します。依存の更新などで版が同じならタグを作成せず、配布をスキップします。
- 同じコミットに同名タグがあれば再利用します。別のコミットを指す場合は停止するため、
  タグを移動せずに次の版を使ってください。ビルドが失敗した場合は同じ実行を再試行できます。
- 従来どおり `v` と数字で始まるタグを手動で push しても配布できます。版と一致するタグを使ってください。
- PR ではビルドと梱包の検証だけを行い、タグ作成・公開は行いません。

同じタグの GitHub Release がなければ、リリースノートを自動生成して新規作成します。
既にある場合はタイトル・本文・公開状態を保ち、アーカイブと `.sha256` の不足分だけを添付します。
既存の Release ではアーカイブを先に追加し、添付を再取得してから検証ファイルを追加します。
同名のアーカイブが先に追加されて競合したら、公開ジョブを再実行してください。
下書きは下書きのままです。すべて揃っている場合は何も変更せずに終了します。

- アーカイブだけがある場合は、GitHub が返す既存アーカイブの SHA-256 から `.sha256` を作ります。
- `.sha256` だけがある場合は、今回の検証ファイルと内容が一致するときだけアーカイブを追加します。
- 添付が未完了、片方のハッシュを確認できない、または照合に失敗した場合は、既存の添付を削除せず停止します。
  対象のファイルを確認し、必要に応じて元のビルドの成果物で組を揃えてから公開ジョブを再実行してください。
