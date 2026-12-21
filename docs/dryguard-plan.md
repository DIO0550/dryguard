# dryguard — 偶発的重複の判定CLI 計画案 v2

## 何を作るか

AIコーディングエージェントは、テキスト的に似たコードを見つけると安易に共通化する。しかし「テキストが似ている」と「変更理由が同じ」は別物で、偶発的な重複 (incidental duplication) を共通化すると間違った抽象化が生まれる。

このツールは、似たコードペアを検出するだけでなく、**型・依存・参照の意味情報から「共通化してよいか / すべきでないか」を理由付きで分類する**。

分類は3種類:

| ラベル | 意味 |
|---|---|
| `EXTRACT-CANDIDATE` | 構造・型・依存ドメインが一致。共通化してよい |
| `DO-NOT-EXTRACT` | 構造は似ているが依存先・呼び出し元のドメインが別。偶発的重複 |
| `REVIEW` | 中間ケース。人間の判断が要る |

出力は text と JSON の両対応。JSONはAIエージェントに読ませて自己修正させる用途を想定する。

対象言語はまず TypeScript、次に Rust。LSPサーバを差し替えれば他言語も足せる設計にしておく（Python / Java / Swift は「Phase 6: 他言語対応」）。

---

## 差別化ポイント

類似コード検出そのものは珍しくない。このツールの価値は以下の3点にあり、いずれも自前で全ステージを持たないと成立しない。

1. **「共通化するな」を言える**。検出だけのツールは重複を報告するだけで、共通化の是非は判断しない。
2. **判断に理由が付く**。ML・埋め込みを使わずルールベースにするのは、説明可能性がこのツールの価値そのものだから。
3. **AIエージェント向けの出力**。人間のリファクタリング支援ではなく、エージェントの自己修正ループに組み込むJSONが一級市民。

Stage 1 を外部ツールに委譲せず自前で持つ理由:

- 検出だけのツールが返すのは類似スコアと `file:line` 程度で、Stage 2 のLSP問い合わせに必要な構造情報は結局自前で取り直しになる
- Stage 3 の判定に効く正規化の粒度を、Stage 1 側で調整できなくなる
- 単一バイナリ配布と dogfooding (Rust製ツールでRustを解析する) が崩れる

---

## アーキテクチャ

3ステージのパイプライン。

```
[Stage 1: 候補抽出]      [Stage 2: 意味情報収集]   [Stage 3: 分類]
 tree-sitter              LSP                      ルールエンジン
  ├ 関数/メソッド単位で    ├ hover (型シグネチャ)     ├ シグナル統合
  │ チャンク化            ├ callHierarchy           ├ ドメイン距離判定
  ├ AST正規化             ├ references              └ 理由付きラベル
  └ 類似ペア列挙          └ documentSymbol
```

### Stage 1: 候補抽出 (LSP不要・高速)

- tree-sitter で関数・メソッド・implブロック単位に分割
- ASTを正規化 (識別子→プレースホルダ、リテラル→型タグ) して Type-2 相当のクローン検出
- 正規化トークン列の類似度で候補ペアを列挙
- 正規化トークンが下限 (`syntax::token` の `MINIMUM_TOKEN_COUNT`) に届かない関数は `scan` の候補列挙に入れない。1〜3 行のアクセサ・委譲は形が 1 つしかなく、どれとも構造類似度 1.0 で並ぶため (Issue #271)。`compare` は名指しされれば比べる
- **同時に import / use 文を収集** し、各チャンクの依存モジュール集合を持たせる (Stage 3 の初期シグナル源)
- 正規化で捨てた葉の綴りも位置ごとに残し、**正規化トークン列が一致するペアに限って**同じ位置どうしを突き合わせる。同じ形のまま別の相手へ委譲する関数（Issue #289）を、構造類似度 1.0 の中から分ける

n² 比較になるため、規模が問題になった時点で MinHash/LSH またはブルームフィルタによる事前フィルタを入れる。**最初から入れない。**

チャンクの単位は**関数・メソッドで確定**。ブロック単位までは落とさない (Issue #18)。自前コーパス (47関数 / 1081ペア) を測ると、ブロック単位にして初めて閾値を超える関数ペアは9件で、内訳はガード節・早期return・フィルタループのcontinueという言語のイディオムだけだった。得るものがイディオムである一方、比較の単位は47→87、ペアは1081→3741に増える。**判定を考えずに書かれた実コードで偽陰性が出たら再検討する** — 計測は `harness/phase0/chunk-unit-probe/`、対象の入手は Issue #88。

### Stage 2: 意味情報収集 (LSP)

候補ペアに対してだけ問い合わせる。全体に投げると rust-analyzer が実用にならない。

`check --diff --staged` では、走査した index を Stage 2 の宣言・参照元の読み取りにも使う。
作業ツリーと異なる担当言語のソースは候補外も含めて問い合わせ前に `didOpen` し、作業ツリーから消えたものを優先する。
宣言の位置を作業ツリーで解決してしまうと、その後 index を開いても位置が合わないため。
ワークスペースの根と問い合わせ対象は引き続き候補から決める。

- **型シグネチャの正規化比較**: hover から取得し、引数名を捨てて型構造で比較。ジェネリクスは単一化を試みる
- **コールグラフ比較**: callHierarchy/outgoingCalls で呼び出し先集合を取り、依存モジュール・型の重なりを測る
- **参照元比較**: references で呼び出し元を取り、それが属するモジュール/ディレクトリ (= ドメイン) を比較。Rust はテスト属性の関数や単純な `cfg(test)` の範囲内の参照を除く。Swift はテストフレームワークの import か、静的に読める SwiftPM マニフェストから除外する。Java は最寄りのプロジェクト直下の `src/test/java` 以下からの参照を除く（`rules/naming.md` の `reference`）。候補を含める `--include-tests` とは独立。参照元を読み取れないときは部分集計せず、理由付きで測れないとする
- Rust は直接囲む impl の対象型・型変数・境界をメソッドの比較に使う。Self とレシーバは対象型へ置換し、型変数は impl / メソッドの束縛元を区別して改名する。直接囲む trait impl に定義された Self::Item と完全修飾形は trait の宣言元を確認して RHS を展開し、impl 型変数と GAT の型引数を代入する。inherent impl・別 trait の impl の中の完全修飾形は implementation で trait の impl を集め、境界を持たず、型変数に使用側の型変数か具体的な型を当てはめるだけで対象型と trait 引数が一致する 1 つ（境界の無い blanket impl を含む）を選んで展開する。関連型 RHS の Self は使用側の impl の対象型を代入する。関連型 RHS の中の投影は RHS を書いた impl を使用側として再帰して開き、入れ子の投影（`<<Self as T>::Item as O>::Out`）は 1 段目が具体的な型に閉じたときだけ型パラメータを持たない 2 段目の impl を選ぶ。trait impl の中の短縮形（Self::Item）が supertrait の関連型を指すなら、supertrait の閉包で definition の所有 trait 以外にその名前を宣言する trait が無いときに、所有 trait の impl を同じ規則で選ぶ。型引数を書いた supertrait・境界を持つ impl の選択と const generics は未対応（inherent impl・無関係な trait の impl の中の短縮形と短縮形の入れ子は rustc が拒否する）
- Swift は引数のラベルを型の一部として残し、内部名を落とす。`T?` / `[T]` / `[K: V]` / `()` は、標準ライブラリを指すと辿れた `Optional` / `Array` / `Dictionary` / `Void` と同じ形にする。レシーバと `init` の値の型は直接囲む型にし、制約付きの extension（`extension Array<Int>` / `extension [Int]` / `extension Array where Element == Int`）は型引数と `where` もレシーバの側に足す。型引数のないレシーバでは、definition が指す利用者の型宣言から型変数を補い、関数の型変数と区別する（別ファイルの拡張を含む、#523）。型名は definition で辿って宣言の場所で比べる。標準ライブラリ以外では、sourcekit-lsp の既知の生成パスから宣言を辿れ、ファイル名と内容が一致すれば、一時ディレクトリを無視して同じインタフェース内の宣言位置を比べる（#522、[照合条件](../rules/architecture.md)）。利用者のソースと sourcekit-lsp の生成インタフェース（標準ライブラリ・Foundation など）の最上位にある `typealias` は右辺へ開き、ジェネリックな `typealias` は使用側の型引数を当てはめる（境界を持つ宣言に型変数を当てる形・型変数を持ちうる宣言の中の `typealias`・生成インタフェースの中で字下げされた `typealias`・右辺を綴らない `typealias`（`NSRange` など。右辺を利用者が書けない標準ライブラリの `AnyObject` だけは宣言の場所で比べる）・ツールチェーンの `.swiftinterface` の `typealias` は、理由付きで測れないとする）
- Swift のメタタイプ（`X.Type` / `P.Protocol`）は基底型の形をメタタイプの構造として比較する。`(any P.Type).Type` の基底に書いた `any` は保持し、メタタイプの基底の直下以外の `any` は外して比べる（`any P` と `P` は同じ existential を指す）。基底型の名前は宣言を辿り、型変数にはエイリアス展開時に型引数を当てはめる。型の深さと展開に上限を設け、上限を超える場合や sourcekit-lsp が definition に宣言の場所を返さない場合は理由付きで測れないとする
- Rust はトレイト境界も考慮。TS / Rust とも型エイリアスを展開する。Rust は引数のないエイリアスの右辺の型名を宣言側ソースから辿り、再輸出・エイリアス連鎖を宣言元の同一性で比較する。型引数と既定の型引数も当てはめるが、ジェネリック宣言の右辺と既定値はプリミティブや束縛された型パラメータに閉じるものに限る。ライフタイム・const 引数、未知の型構文、循環・展開上限は理由付きで測れないとする。直接の配列長と型引数のないエイリアス RHS の配列長は、宣言側の整数・usize 定数の連鎖・`+ - * / %` を評価する。hover の `{const}` はソースとの型構造の対応を確認してから復元する。中間値も65535以下に限り、式・連鎖・評価量に上限を設ける。未対応・循環・上限・対応不能は理由付きで測れないとする（詳細は `rules/architecture.md`）

### Stage 3: 分類

シグナルを統合してルールベース (閾値 + 決定木) で判定。

| シグナル | 共通化候補に傾く | 非推奨に傾く |
|---|---|---|
| 型シグネチャ | 単一化可能 | 単一化不能 / 別ドメインの型 |
| 呼び出し先 | 同じユーティリティ/型に依存 | 依存先モジュールが別ドメイン |
| 葉の綴り（同じ位置の名前・リテラル） | — （違いが無くても傾けない） | 正規化トークン列が揃うのに、束縛した名前の付け替えでない差し替えがある。同じドメインでも `REVIEW` に留める（Issue #289） |
| 呼び出し元 | 同一レイヤー・同一機能 | 別機能・別レイヤーに分布 |
| モジュール距離 | 近い | 遠い (billing/ vs inventory/ など) |

ドメイン境界の自動推定は難しいので、ディレクトリ構造ベース + `dryguard.toml` での手動宣言を併用する。

宣言はパスの glob で、ファイル単位まで書く（Issue #36 で決めた。実装は Issue #237）。

```toml
[domains]
billing = ["src/billing/**", "src/**/invoice*.ts"]
inventory = ["src/inventory/**", "src/**/product*.ts"]
```

- **宣言が推定に勝つ。** 宣言に当たったファイルは、ディレクトリから出していたドメインを宣言の名前で置き換える（モジュール距離・呼び出し元ドメイン・呼び出し先ドメインの 3 つ。呼び出し先は #36 の後に判定へ入ったので #237 で足した）。呼び出し元・呼び出し先の**観測**そのものは宣言で上書きしない
- **1 つのファイルが名前の違う 2 つの宣言に当たったら、どちらかを選ばない。** 比べる 2 ファイル（`scan` なら走査対象すべて）は判定の前に止め、参照元・呼び出し先はそのシグナルを「測れない」にする（サーバが答えるまで分からず、止めると出せていた候補ペアまで捨てる）
- **宣言に当たらないファイルは推定のまま。** 宣言が無ければ今と同じ判定になる
- 関数単位の宣言は持たない。1 つのファイルに別の機能が同居する形は、呼び出し元の観測で分かれる

層で分けたレイアウト（`controllers/` `services/` `repositories/` の下に複数の機能が並ぶ）では、ディレクトリからの推定が別の機能を同じドメインに畳む。自前の置き方のコーパス（`tests/layouts/`）では、候補 23 ペアのうち 16 ペアで、正解のドメインで出し直すとラベルが変わった。ただしこれは外れ方の証拠であって頻度の証拠ではなく、頻度は実コードで測る（Issue #88）。

---

## 作る順番 — 縦切り (walking skeleton)

各ステージを順に完成させる横切りではなく、**全ステージを雑に貫通させてから厚くする**。理由は、このツールの価値がすべて Stage 3 にあるため。Stage 1 を作り込んでから Stage 2 に進むと、価値のある部分に到達する前に既存ツールの再実装で消耗する。

### Phase 0: 貫通させる (LSPなし)

目的は動くツールを作ることではなく、**仮説を検証すること**。

> 実際のコードベースに「構造は似ているが依存ドメインが違うペア」は、意味のある頻度で存在するのか？

- 対象は TS のみ / コマンドは `compare <locA> <locB>` のみ / 出力は text のみ
- Stage 1 は Jaccard の素朴な実装。精度は求めない
- Stage 2 は**飛ばす**。ドメインシグナルは import 文 + ディレクトリ距離のみ
- Stage 3 はハードコードの閾値で3ラベルを出す

これを自分のリポジトリ (`pdfmod`, `coding-task-lab` など) に当てて、`DO-NOT-EXTRACT` が実際に出るか見る。出ないなら LSP を書く前に方針を見直せる。

### Phase 1: Stage 1 を厚くする

- tree-sitter に移行、AST正規化を入れる
- `scan` コマンド (コードベース全体)
- 規模が問題になったら事前フィルタ

### Phase 2: Stage 2 を入れる (TS)

- typescript-language-server を子プロセスで起動、JSON-RPC クライアント自作
- hover / references を Stage 3 のシグナルに追加
- ここで初めて「型シグネチャ単一化可能」判定が入り、`EXTRACT-CANDIDATE` 側の精度が上がる

### Phase 3: Stage 3 を厚くする

- callHierarchy 統合
- 判定ルールを整理し、`--explain` でシグナル値を全表示
- 閾値の設定ファイル外出しは**この段階で**。Phase 0-2 はハードコードで、実際に調整したくなった項目だけ切り出す

### Phase 4: Rust 対応

- rust-analyzer。起動が重いのでキャッシュ戦略は使ってみてから考える
- ここから dogfooding が効く

### Phase 5: エージェント連携

- `check --diff` (git diff範囲のみ)
- JSONスキーマ整備（`docs/json-output.schema.json`・読み方と版の扱いは `docs/json-output.md`。Issue #44）
- pre-commit フック・CI の導入例、バイナリ配布、理由付きのペア単位除外は [導入ガイド](integration.md)（Issue #45）

### Phase 6: 他言語対応

- Python / Java / Swift を、TypeScript・Rust と同じ 3 ステージ（候補抽出 → 意味情報収集 → 分類）で扱う (Issue #360)
- 「LSPサーバを差し替えれば他言語も足せる設計にしておく」（「何を作るか」）を、実際に 3 言語足して確かめる回でもある
- 参照元のテスト範囲の除外（Rust の `syntax::rust_test_scope` に当たるもの）は、各言語の実コーパスで、テスト内の参照が呼び出し元ドメインを歪めるかを測ってから起こす。Swift はテストフレームワークの import（`syntax::swift_test_source`、#520）と SwiftPM のテストターゲット（`syntax::swift_package`、#554）を印にする。Java は下の実測を受けて、Maven 標準配置の `src/test/java` を使う（#624）

進め方は 2 段。

1. **準備（言語に依存しない）**: 「Rust か、そうでなければ TypeScript」の 2 択で書かれた分岐を、網羅 `match` か grammar ごとに引く並びに直す。3 つ目の grammar を足したとき、2 択のままだと**コンパイルエラーにならずに TypeScript 側へ倒れる**。先に直すと、言語ごとの作業は「variant を足して、コンパイラが指す場所を埋める」形になる
2. **言語ごと**: Phase 4（Rust、Issue #37 → #41）と同じ順で縦に通す。Stage 1（grammar・チャンク・正規化・import・葉の綴り）→ 走査と CLI → Stage 2（サーバ・CI・型シグネチャ）→ 実コーパスで測る。言語の順番は決めない（3 言語は互いに独立で、準備だけが共通の前提）

#### Java の実コーパス

**変更前の測定（#396）**。この時点では、比較候補からテストメソッドを外しても、テストからの参照を呼び出し元に数えていた。

[Apache Commons CLI 1.6.0](https://github.com/apache/commons-cli/tree/0d29a55998aa52be8832497527e266630f97c371)（Maven 単一モジュール）のルートを対象に、dryguard `a3ede60` の release ビルドを使い、`dryguard scan corpus --lang java --explain --format json` を実行した（`corpus` はチェックアウト先）。環境は GitHub Actions の Ubuntu、Temurin 25.0.5.1、jdtls 1.63.0。[Issue #396](https://github.com/DIO0550/dryguard/issues/396) に手順と[計測ログ](https://github.com/DIO0550/dryguard/actions/runs/50494417148/job/155803922025)を記録した。

| JSON の集計項目 | テストを含むルート | `src/test` を退避 |
|---|---:|---:|
| ファイル / 比較対象のチャンク | 52 / 195 | 23 / 173 |
| 外した `test function` / `undersized chunk` | 317 / 101 | 0 / 100 |
| 候補ペア | 270 | 243 |
| EXTRACT-CANDIDATE / DO-NOT-EXTRACT / REVIEW | 12 / 7 / 251 | 10 / 0 / 233 |
| 型シグネチャの measured / unmeasurable / not-asked | 270 / 0 / 0 | 243 / 0 / 0 |
| measured のうち単一化可能 / 単一化不能 | 17 / 253 | 17 / 226 |
| 呼び出し元の measured / no-references | 215 / 55 | 65 / 178 |
| 呼び出し先の measured / no-callees | 216 / 54 | 189 / 54 |

テストを含む初回の走査は 39.73 秒。stdio の中継で測ると、jdtls への `initialize` 送信から最後の解析応答まで 38.78 秒、要求の応答待ちにサーバからフレームが届かなかった最長の間隔は 4.60 秒（`initialize` 中）だった。終了処理はこの区間に含めない。

**変更前のテスト参照の影響**。候補は本番同士 243 組、本番とテスト 9 組、テスト同士 18 組。注釈のないヘルパーなどは比較対象に残る。本番同士の候補はテスト退避の前後でファイル・行番号まで一致した。このうち呼び出し元を測れた 205 組中 175 組にテストからの参照があった。退避すると 140 組が `no-references` になり、両方で測れたうち 29 組は重なりが変わった。呼び出し元の傾きが変わったのは 150 組。最終判定は EXTRACT-CANDIDATE の 2 組と DO-NOT-EXTRACT の 7 組が REVIEW に変わった。

**ソースとの照合**。以下はテストを含む走査での例で、位置は `src/main/java/org/apache/commons/cli/` 以下。偽陽性は、共通化する処理がすでに別メソッドにあるか、共通部分が小さく、まとめると異なる条件や状態更新を持ち込むと判断した例（#625）。標本から全体の誤検出率は求めていない。

| 位置 | 判定 | 読み取れたこと |
|---|---|---|
| `DefaultParser.java:575 / 633` | EXTRACT-CANDIDATE | 偽陽性。`isArgument` は `isOption` を呼んで結果を反転し、負数も許す。すでに共通部分を呼び出している。 |
| `DefaultParser.java:734 / 748` | EXTRACT-CANDIDATE | 偽陽性。引用符を外す設定が未指定のときに結果が逆になる。変換はすでに `Util` に委譲している。 |
| `Option.java:422 / 451` | EXTRACT-CANDIDATE | 偽陽性。格納時の個数上限と、値を処理する前の引数禁止をそれぞれ検査する。 |
| `Options.java:276 / 288` | EXTRACT-CANDIDATE | 偽陽性。ハイフンの除去は共通化済み。長い名前だけを探すか、短い名前も探すかが違う。 |
| `PosixParser.java:210 / 232` | EXTRACT-CANDIDATE | 偽陽性。非オプションで区切りを挿入する処理と、現在のオプションを更新する処理。末尾のトークン追加は共通。 |
| `OptionBuilder.java:162 / 198` | EXTRACT-CANDIDATE | テストからの参照だけで重なり 1。後者だけが省略可否も設定する。退避後は REVIEW。 |
| `OptionBuilder.java:248 / 260` | REVIEW | 同じパッケージの `Option` を使うクラスで import はなく `no-declarations`。構造類似度は 1 でも代入先の `argName` と `description` の違いを拾う。 |
| `CommandLine.java:180 / 209` | REVIEW | 部分的な共通化の見落とし。引数が `Option` と `String` で単一化できないが、値が 1 個なら文字列 `"true"` を補う処理は同じ。 |
| `DefaultParser.java:347 / 380` | EXTRACT-CANDIDATE | 妥当。`=` の有無にかかわらず、長いオプション名の候補から曖昧さを判定する部分が重複する。 |

`Option.java` のメソッドを一つずつ同名のクラスに抜き出して別途走査すると、`getArgName`・`setArgName`・`hashCode` は `undersized chunk` になり、`equals` と引数なしの `getValue` は比較対象に残った。定型かどうかをメソッド名だけでは決めていない。

**テスト参照を除いた再測定（[#624](https://github.com/DIO0550/dryguard/issues/624)）**。同じコーパス・JDK・jdtls・走査コマンドで [dryguard `e5467e2`](https://github.com/DIO0550/dryguard/commit/e5467e215b65ef373abd50ce86e6b3d6270e4199) を[再測定した](https://github.com/DIO0550/dryguard/actions/runs/50499201984/job/155818555715)。参照元の最寄りのプロジェクト直下の `src/test/java` からの参照を、注釈のないヘルパーも含めて集計前に除いた。候補を選ぶ条件は変えていない。

| 集計対象 | 候補 | 呼び出し元の measured / no-references | EXTRACT-CANDIDATE / DO-NOT-EXTRACT / REVIEW |
|---|---:|---:|---:|
| テストを含むルートの全候補 | 270 | 65 / 205 | 10 / 0 / 260 |
| うち本番同士 | 243 | 65 / 178 | 10 / 0 / 233 |
| `src/test` を退避 | 243 | 65 / 178 | 10 / 0 / 233 |

本番同士の候補を両側のファイルと行番号で突き合わせると、退避前後で呼び出し元のドメイン・件数・重なり・測れない理由と最終判定がすべて一致した（`MAIN 243 0 0`、`CHANGES Counter()`）。変更前に退避で判定が変わった 9 組は、テストを置いたままでも `no-references` で REVIEW になった。`OptionBuilder.java:162 / 198` は両側、`HelpFormatter.java:901` と `Option.java:840` は前者だけがテストからの参照しか持たなかった。

##### 共通化できる処理が残っているか（[#625](https://github.com/DIO0550/dryguard/issues/625)）

**Java の判定変更は見送る。** 長いオプション名の曖昧さを調べる処理は、前後の処理が違っても切り出せる。一方、区切りの挿入とオプションの選択は、どちらも最後にトークンを追加するだけではまとめにくい。この違いを、上の #624 の測定で残った候補から調べた。

**対象の再現**。上記の #396 と #624 のログから、[集計手順](https://github.com/DIO0550/dryguard/blob/51ee88234dc3667b35ddbb1007cfae5fd7b6b254/.github/workflows/measure-java.yml#L144-L153)の `PAIR`（テストを置いたままの走査）を取り出す。左右のファイル名と開始行で照合すると、#396 の EXTRACT-CANDIDATE 12 組のうち `OptionBuilder.java:162 / 198` と `173 / 185` が REVIEW に移り、新たに加わった組はない。以下では残る 10 組のうち、Issue で先に正例・反例を決めた 4 組だけで誤りを数える。

両ジョブのタイムスタンプ付きログをそれぞれ `396.log`、`624.log` に保存すると、次の差分には `OptionBuilder` の 2 行だけが削除として出る。

```bash
for log in 396.log 624.log; do
  sed -n 's/^.*Z PAIR //p' "$log" |
    jq -r 'select(.[2]=="EXTRACT-CANDIDATE") | [.[0], .[1], .[3]["structural-similarity"].similarity, .[3]["leaf-divergence"].reason] | @tsv' |
    sort > "$log.tsv"
done
diff -u 396.log.tsv 624.log.tsv
```

| 同じファイル内の開始行 | 構造類似度 | 共通化の判断と根拠 |
|---|---:|---|
| `DefaultParser.java:347 / 380` | 0.5753 | 残す。354–360 / 381–387 で、候補なしの処理、複数候補で完全一致がない場合の例外、キーの選択が揃う。`=` の右辺の処理は外に残せる。 |
| `DefaultParser.java:575 / 633` | 0.8286 | 要確認。`isArgument` は既存の `isOption` を否定し、負数を許す。長短のオプション判定はすでに共有している。 |
| `Option.java:422 / 451` | 0.6250 | 要確認。同じ例外型でも、格納可能かと引数禁止かで条件が違う。451 側は `processValue` を経て 422 側の `add` を使う（749、760 行）。 |
| `PosixParser.java:210 / 232` | 0.5333 | 要確認。`eatTheRest` を立てる条件が異なる。片方は `"--"` を追加し、もう片方は `currentOption` を更新する。共通の末尾は `tokens.add` だけ。 |

4 組とも型は単一化可能、モジュール間距離は 0、import・呼び出し元・呼び出し先の重なりは各 1。10 組とも `leaf-divergence` は `not-asked / unaligned-tokens` で、同じ位置の葉を比べる #289 の対象外。構造類似度の下限を正例の値まで上げても、上位に反例が 2 組残る。

**候補を絞った場合の比較**。各行は独立した試算。残さない組は REVIEW に回すと仮定し、反例を残せば誤検出、正例を外せば見落としと数えた。類似度の比較には丸める前の値を使った。

| EXTRACT-CANDIDATE に残す条件 | 誤検出（反例 3 組中） | 見落とし（正例 1 組中） |
|---|---:|---:|
| 現状 | 3 | 0 |
| 正規化トークン列が揃う | 0 | 1 |
| 構造類似度が正例以上 | 2 | 0 |
| 本体に同名のメソッド呼び出しがある（コンストラクタを除く） | 1 | 0 |
| 同じ条件で同じ処理を行う分岐がある | 0 | 0 |

最後の行は固定版のソースで、`if` または `else if` の条件式と直後のブロックを一緒に照合した。空白・コメントを除き、演算子・呼び出し先・リテラルを保つ。347 側で切り出した名前 `opt` を 380 側の `token` に対応させると、空の場合と曖昧な場合の両方が一致する。メソッド全体での一括置換はできない。

**残り 6 組での限界**。同じ分岐があるのは `DefaultParser.java:594 / 642` だけ。入力の先頭と長さを検査して `false` を返す部分は同じでも、続く長短の判定は異なる。`734 / 748` は同じ変換を呼ぶが、設定が `null` のときの結果が逆になる。`Options.java:276 / 288` と `288 / 301` もハイフン除去は共通化済み。一方、分岐を必須にすると `Option.java:146 / 203` の引数個数の設定や `Options.java:131 / 182` の生成・登録のような、分岐の外にある部分的な重複も落ちる。この 6 組には一律に正解ラベルを付けていない。

**既存の見落とし**。`CommandLine.java:180 / 209` は値が 1 個なら `"true"` を補う分岐も、2 個以上なら先頭の 2 個を使う分岐も揃う。引数型が単一化できず既に REVIEW のため、候補を絞る規則では拾えない。上表の見落としには含めていない。

分岐の一致は人が共通部分を探す手掛かりになるが、一致しないことを降格の根拠にするには正例が少なく、分岐を持たない処理もある。再検討するなら Java の `syntax` で一致した範囲を取り、`classification` での扱いと分けて検証する。回帰条件は指定の正例を残し、反例 3 組を REVIEW に回し、別のコーパスで分岐のない正例も維持すること。型の不一致を覆す判定、テスト参照の扱い、全言語の閾値は変えない。

#### Swift の実コーパス（Issue #408）

apple/swift-argument-parser 1.6.1（SwiftPM の単一パッケージ。`Sources` / `Tests` / `Examples` / `Plugins` / `Tools` を含むルートを渡す）に、`main` 14f7401 の release ビルドで `scan --lang swift --explain --format json` を走らせた。sourcekit-lsp は Swift 6.4.2。

| 項目 | 数 |
|---|---|
| ファイル / チャンク | 160 / 964 |
| 外した `test function` / `undersized chunk` | 66 / 118 |
| 候補ペア | 10,291（うち `Tests` 同士 9,625） |
| 判定 | EXTRACT-CANDIDATE 2,257 / DO-NOT-EXTRACT 65 / REVIEW 7,969 |
| 型シグネチャ | 単一化可能 3,724 / 単一化不能 6,176 / 測れない 391（`untraced-type-name` 227・`unopened-type-name` 156・`no-type-there` 8） |
| 呼び出し元ドメイン | 測れた 519 / `no-references` 9,772 |

sourcekit-lsp の時間（中継スクリプトがフレームの受け渡し時刻を記録。最長の沈黙は、応答を待っている要求があるあいだにサーバから何も届かなかった最長の間隔）:

| 条件 | 握手から最後の答え | index の同期 | 最長の沈黙 | 参照元 |
|---|---|---|---|---|
| background indexing 有効・`.build` 無し・ツールチェーンの初回起動 | 104.75 秒 | 32.6 秒 | 18.20 秒（`initialize`） | 測れる |
| 同じ・2 回目以降 | 62.16 秒 | 12.7 秒 | 1.17 秒 | 測れる |
| 無効・`.build` 無し | 49.51 秒 | 0.24 秒 | 1.19 秒 | **全件空** |
| 無効・`swift build --build-tests`（既定の swiftbuild）の後 | 57.28 秒 | 1.91 秒 | 0.85 秒 | **全件空**（index store が作られない） |
| 無効・`swift build --build-tests --build-system native` の後 | 65.54 秒 | 0.21 秒 | 1.58 秒 | 測れる（ただし `.build` の生成物が参照元に入る） |

最長の沈黙は `silence limit`（120 秒）に対して十分小さい。出力の JSON は有効の回の 1 回目と 3 回目で同じだった。

読んだペアと原因の分類:

| ペア | 判定 | 読み | 原因 |
|---|---|---|---|
| `Tests/…/EqualsEndToEndTests.swift:60` / `:78` ほか 9,625 件 | REVIEW / EXTRACT-CANDIDATE | `extension XxxTests` に書いたテストメソッドが外れない | `test function` の印（Issue #521） |
| `Sources/ArgumentParserTestHelpers/TestHelpers.swift:124` / `:138` | EXTRACT-CANDIDATE | 呼び出し元の重なりがテストからの参照だけで作られている | テスト内の参照元（Issue #520） |
| `Sources/ArgumentParserTestHelpers/StringHelpers.swift:22` / `:29` | DO-NOT-EXTRACT | 答えは妥当だが、決めたのは別々のテストから呼ばれていること | テスト内の参照元（Issue #520） |
| `Plugins/GenerateManual/PackagePlugin+Helpers.swift` と `Plugins/GenerateDoccReference/` の同名ファイル（7 件） | REVIEW（偽陰性） | コピーしたファイルなのに型シグネチャが単一化不能。`PackagePlugin` の型の definition が、問い合わせたモジュールごとに別の生成インタフェースを指す | 言語固有: ソースの無いモジュール（Issue #522） |
| `Sources/ArgumentParser/Parsable Properties/Option.swift:735` / `:775` ほか `init<T>` の群 | REVIEW | hover の `where Value == [T]` の `Value`（囲む型の型変数）が「尋ねていない」 | `init` の定型（Issue #523） |
| `Parsable Types/CommandGroup.swift:21` / `ArgumentParserToolInfo/ToolInfo.swift:127`（フィールドへ代入するだけの `init`） | DO-NOT-EXTRACT | 妥当 | `init` の定型 |
| `Parsing/InputOrigin.swift:117` / `Parsing/SplitArguments.swift:143`（別々の型の `Comparable` の `<`） | DO-NOT-EXTRACT | 妥当 | protocol 準拠の定型 |
| `Tools/generate-docc-reference/Extensions/ArgumentParser+Markdown.swift:114` / `:154`（`usage()` / `identity()`） | EXTRACT-CANDIDATE | 妥当（名前の組み立てが重複している） | — |

上の表は Issue #520 の前の測定。#520（XCTest / Testing を import するファイルの参照を除く）の後に同じルートで測り直すと、`caller-domain-overlap` が測れたペアのうち参照元に `Tests/` のドメインが入るのは 445 → 27（残りはすべて XCTest を import しない `Tests/ArgumentParserPackageManagerTests/PackageManager`。Issue #554）、測れたペアは 519 → 147 だった。`swift build --build-tests --build-system native` の後に background indexing を切った回では、参照元に `.build` のドメインが入るペアが 9,567 → 0（SwiftPM の生成物は `import XCTest` を書く）。

Issue #554 では、同じ Swift Argument Parser 1.6.1 を sourcekit-lsp 6.4.2 で `scan . --lang swift --explain --format json` し直した。参照元に `Tests/ArgumentParserPackageManagerTests/PackageManager` のドメインが入るペアは main（`5ae71ba`）の 28 から 0、`caller-domain-overlap` が測れたペアは 149 から 135 になった。

Issue #521 では、Swift Argument Parser 1.6.1（`309a47b`）を修正前（`cb8abec`）と修正後の両方で `dryguard scan --lang swift --format json <root>` した。sourcekit-lsp は無い環境で、分類結果ではなく Stage 1 の件数を比較した。別ファイルの拡張先は、SwiftPM の同じテストターゲットに属すると確かめたものだけを照合した。除外した `test function`（`walked.excluded_test_functions`）は 66 → 523、候補ペア（`candidate_pairs`）は 10,677 → 706、そのうち両方のパスが `Tests/` 下にあるものは 9,993 → 22 になった。

同じモジュールのファイルどうしは `import` を書かないので、`Sources` 同士の 564 ペアのうち 544 ペアで依存先の重なりは `no-declarations`（測れない）だった。判定は呼び出し先ドメインとモジュール距離が持つ。

#### 言語を足すときに触る場所

言語ごとの作業の順（Stage 1 の `syntax` → 走査と CLI → Stage 2 の `lsp` / `semantics` / `pipeline` → CI）に、モジュールの責務（`rules/architecture.md`「3 ステージのパイプライン」）ごとにまとめて並べる。**行番号ではなく関数名・定数名で指す** — 準備の Issue が入るたびに行も形も変わるため。「今の形」の欄は Issue #360 の時点（`main` 6b99873）のもので、準備が済んだ行から古くなる。

| モジュール | 場所 | 言語ごとに足すもの | 今の形 |
|---|---|---|---|
| `syntax::tree` | `Grammar`・`READABLE_EXTENSIONS`・`Grammar::language`、`Cargo.toml`（grammar クレートは `harness/deps/resolve.sh add` で足す） | variant・拡張子・tree-sitter の言語 | `language` は網羅 `match`、拡張子は `READABLE_EXTENSIONS` の表（漏れても読めないだけ。`Grammar::of_path` と、`compare` が読めない拡張子を断るときの案内の文言がこの表を引く） |
| `syntax::tree` | `Grammar::same_language_as` | 同じ言語として比べる grammar の組 | **2 択**（`matches!`。足さないと新しい言語のチャンク同士が比べられない） |
| `syntax::tree` | `TRANSPARENT_EXPRESSION_KINDS` | 値を通すだけの包みの種別 | 全 grammar に当たる TypeScript の表 |
| `syntax::chunk` | `is_chunk_node`・`CHUNK_KINDS` | チャンクにするノードの種別 | **2 択**（Rust でなければ TypeScript の表） |
| `syntax::chunk` | `Chunk::from_node` の `annotated` / `overload_declarations` / `type_references`、`OVERLOAD_DECLARATION_KINDS`・`PARAMETER_KINDS`・`TYPE_ASSERTION_KINDS` | 注釈を省ける位置・オーバーロード宣言・型名の集め方 | **2 択が 3 箇所**（Rust でなければ TypeScript の表） |
| `syntax::chunk` | `Chunk::from_node` の `rust_impl_header` | 囲む宣言のヘッダーを運ぶか | 網羅 `match` |
| `syntax::chunk` | `is_test_function` | `test function` の印 | 網羅 `match` |
| `syntax::token` | `NAME_KINDS`・`LITERAL_KINDS`・`COMMENT_KINDS` | 名前・リテラル・コメントのノード種別 | grammar を引数に取らない 1 つの表。**種別名が文法をまたいで別の意味にならないか**を確かめて足す |
| `syntax::import` | `ImportSet::from_tree`、`DEPENDENCY_STATEMENT_KINDS`・`IMPORT_EXPORT_KINDS`・`TYPE_ONLY_KINDS` ほか TypeScript の種別の表 | 依存の宣言の読み方と、`module path` への解決 | **2 択**（Rust でなければ TypeScript） |
| `syntax::leaf_divergence` | `signature_type_nodes_of` の引数の種別・`bound_names_of` の束縛の集め方 | 引数の種別・束縛の形 | 網羅 `match` が 2 箇所 |
| `syntax::leaf_divergence` | `BINDABLE_LEAF_KINDS`・`OUTSIDE_NAME_PARENT_KINDS`・`OUTSIDE_NAME_FIELDS` | 束縛として扱う葉・外の名前を指す親の種別と位置 | 全 grammar に当たる表 |
| `codebase` | `SourceLanguage`・`SourceLanguage::accepts` | variant と、走査・`compare` で受け付ける grammar | 網羅 `match`（言語と grammar の組） |
| `codebase` | `EXCLUDED_DIRECTORY_NAMES` | 降りない生成物・依存の置き場（Python の `.venv` など） | 全言語共通の表 |
| `cli` | `LanguageOption` | `--lang` の値 | enum |
| 入口（`main.rs`） | `source_language_of` | `--lang` から `SourceLanguage` へ | 網羅 `match` |
| 入口（`main.rs`） | `language_servers`（`report_scan` / `report_check` / `report_compare` が使うサーバの並び） | 言語ごとのサーバ。**並べ忘れると、その言語の候補ペアは尋ねずに `NotAsked` になり、`--fail-on` でも終了コード 2 にならない**（Issue #43） | TypeScript と Rust の 2 本を固定で渡す |
| `lsp` | `ServerLanguage`・`ServerCommand`（`*_SERVER`・`*_PROJECT_MARKERS`・`ServerCommand::rust` に当たる組み立て） | 起動方法・`project marker`・言語 | variant は enum。`ServerCommand::new` は独自サーバを TypeScript として扱う |
| `lsp` | `ServerCommand::supports` | そのサーバが尋ねられる grammar | `ServerLanguage` × `Grammar` の網羅 `match`（Issue #363） |
| `lsp` | `ServerLanguage::hover_fences` | hover のどのコードフェンスに綴りがあるか（試す順） | 網羅 `match`。`lsp::hover` は値を受け取るだけ（Issue #367） |
| `lsp` | `ServerLanguage::settled_attempts` | 読み込み中の答えを捨てて尋ね直す回数 | 網羅 `match`。`lsp::connection` は値を受け取るだけ（Issue #367） |
| `lsp` | `ServerLanguage::query_progress_titles` | 問い合わせ自身が始める作業の題（`query progress`。触れても答えを捨てない） | 網羅 `match`。`lsp::connection` は値を受け取るだけ（Issue #504） |
| `lsp` | `ServerLanguage::asks_project_membership` | `project membership` を尋ねるか | 網羅 `match`。`Session::needs_project_membership_query` はこれを返すだけ（Issue #367） |
| `lsp::document` | `LanguageId`・`LanguageId::from_grammar` | `language id` の綴り | 網羅 `match` |
| `semantics::type_signature` | `type_signature_outcome_of` / `rust_type_signature_outcome_of` の系統 | hover の綴りから型シグネチャを組む系統 | TypeScript と Rust の 2 系統 |
| `syntax::type_spelling` / `syntax::type_structure`（Rust は `syntax::rust_callable`） | 綴りを構文解析する箇所 | hover の綴りの読み取り | `Grammar::TypeScript` 決め打ち |
| `pipeline` | `resolved_type_signature_outcome_of` | 型シグネチャの系統の振り分け | **2 択**（Rust でなければ TypeScript） |
| `pipeline` | `LanguageServers`・`ServedSemantics`（`scan_of_chunks` が grammar からサーバを引き、チャンクへ意味情報を配る） | 言語ごとのサーバと意味情報 | **2 本固定**。配り方は Rust でなければ TypeScript の意味情報を当てる |
| CI | `.github/workflows/rust.yml` の「LSP サーバ」「rust-analyzer」の段 | サーバの導入。npm 配布なら「LSP サーバ」の段に倣う（`harness/deps/resolve-node.sh` と `pnpm-lock.yaml`）。それ以外は「rust-analyzer」の段に倣い、版を固定して取り sha256 で確かめる | 「LSP サーバ」が `pnpm install --frozen-lockfile` で typescript-language-server、「rust-analyzer」が curl と `sha256sum --check` で rust-analyzer |
| テスト | 実サーバのテスト（TypeScript は `tests/semantics.rs`、Rust は `tests/rust_lsp.rs`、Swift は `tests/swift_lsp.rs`）・`tests/language_cli.rs`・`tests/fixtures/` | 実サーバのテスト（`#[ignore]`、CI の `cargo test -- --ignored` が走らせる）・CLI の言語の振り分け・フィクスチャ | 言語ごと |

**触らなくてよいもの**: `semantics::caller_domain` の `ReferenceSources::is_test` は grammar の網羅 `match` で、Rust・Swift・Java でテストからの参照を除く。新しい言語は variant を足した時点でコンパイラがここを指すので、TypeScript と同じく全部数えるか、テスト参照の除外を足すかを決める（上のスコープ外どおり、測ってから足す）。`codebase::typescript_paths_of` と `pipeline::scan_of` は名前どおり TypeScript 専用の入口で、**`SourceLanguage::accepts` を網羅 `match` に直した後なら**言語を足しても黙って倒れない（直す前は `grammar != Grammar::Rust` なので、新しい言語のファイルまで拾う）。

**コード以外で言語を並べている場所**も同じ回に直す: `README.md`（`--lang`・`--include-tests`・拡張子・サーバ）、`AGENTS.md`「プロジェクト構成」（外部依存・LSP サーバ）、この計画書の「CLI 仕様 (案)」と「技術スタック」、`rules/naming.md` の語彙表（`grammar`・`test function`・`project marker`・`language id`）。

---

## CLI仕様 (案)

```
dryguard compare <locA> <locB>   # 特定の2関数を比較 (file:line)   [Phase 0]
dryguard scan [path]             # コードベース全体をスキャン       [Phase 1]
dryguard check --diff [rev]      # git diff範囲のみ (フック用)      [Phase 5]
dryguard check --diff --staged   # ステージ済みの変更だけ (pre-commit 用) [Phase 5]

オプション:
  --lang ts|rust|swift|java|auto
  --format text|json
  --threshold <0-1>
  --fail-on do-not-extract        # 除外されていない非推奨ペアがあれば exit 1 (検査が未完了なら exit 2)
  --explain                      # 判定根拠のシグナル値を全表示
  --include-tests                # scan / check のみ。Rust / TypeScript / Java / Swift のテスト関数も比較する (既定は外す)
```

`--lang` の値は言語を 1 つ足すたびに増える（Phase 6 で 3 言語分。綴りは言語ごとの Issue で決める）。値は enum の `LanguageOption` が持ち、**選択肢と、それが変える振る舞いは同じ差分に入れる**（`rules/coding.md`「値の語彙を型で閉じる」）。`--include-tests` が外す `test function` の印も、言語ごとに決めて足す。

出力イメージ:

```
[DO-NOT-EXTRACT] src/billing/discount.ts:42 <-> src/inventory/reorder.ts:18
  構造類似度: 0.91
  理由: 依存先ドメイン不一致 (billing::Invoice vs inventory::Stock)
        呼び出し元も別機能に分布 (billing 3件 / inventory 5件)
  提案: 偶発的な重複の可能性が高い。共通化せず分離を維持。

[EXTRACT-CANDIDATE] src/utils/formatDate.ts:10 <-> src/report/dateHelper.ts:5
  構造類似度: 0.95 / 型シグネチャ: 単一化可能
  理由: 依存先・参照元パターンが一致
```

---

## 技術スタック

実装言語は **Rust**。

- tree-sitter のネイティブバインディングが最もまとも
- `lsp-types` + 自前 JSON-RPC クライアント (子プロセスで LSP サーバ起動)
- 単一バイナリで配布が楽、Rust解析対象なので dogfooding できる
- その他: `rayon` (Stage 1 並列化), `serde`, `clap`

LSPサーバ: TS は typescript-language-server、Rust は rust-analyzer。Phase 6 で Python は pyright、Java は Eclipse JDT Language Server（jdtls）、Swift は sourcekit-lsp を足す（配布形は言語ごとの親 Issue #368 / #369 / #370。hover の綴りの形・references / callHierarchy の対応・読み込みの待ち時間は、各言語の「実サーバで確かめる」Issue が最初に測る。Swift は #406 で測り、sourcekit-lsp は index を作り終える前の references / callHierarchy に進捗を始める前から空を返すので、握手の後に `workspace/synchronize` で index を待つ。jdtls は #394 で測り、1.63.0 は JDK 25 を要し、references は `pom.xml` の下では別ファイルから返るが印の無いディレクトリでは返らず（Gradle は未確認）、hover は `MarkedString` の配列で返り（綴りは言語付きの要素にあり、#503 でそこから読む）、callHierarchy は尋ねるたびに作業の進捗を始める（題 `Background task`。#504 でその題の作業を `query progress` として、答えを捨てる理由から外す）。pyright は未実測）。

---

## リスクと対処

| リスク | 対処 |
|---|---|
| そもそも偶発的重複が見つからない | Phase 0 で最初に検証する。ここで潰れるなら安いうちに潰す |
| rust-analyzer の起動・インデックスが遅い | 候補確定後にまとめて問い合わせる。それでも遅ければデーモンモード検討 |
| callHierarchy がサーバによって不安定 | references ベースのフォールバックを用意 |
| LSPサーバが黙り込むとCLIが止まる | 何も送ってこない時間（沈黙）が 120 秒を超えたら止め、`exit` の後 10 秒で終わらなければ kill する (Issue #108)。合計時間ではなく沈黙で切るのは、rust-analyzer が読み込みの間ずっと進捗を流すため（実測の最長の沈黙 6.69 秒に対して、落ち着くまでの合計は 6.6〜24.4 秒と揺れる）。合計で切ると正常に遅いサーバを殺す。ただし通知・サーバの要求だけを流し続けて答えないサーバは沈黙にならないので、要求 1 本の応答・始まった作業の終わりを待つ合計に 30 分の安全網を置く（1 回の待ちの実測の最長は dryguard 自身で 15.2 秒、tokio 1.40.0 で 29.03 秒。Issue #319）。1 フレームを少しずつ送り続けるサーバも沈黙にならないので、この安全網はフレームの途中で続きを受け取った後にも確かめる（Issue #347）。書き込みも、1 塊（8 KiB）が 120 秒受け取られなければ止める（stdin を読まないサーバにパイプのバッファを超えるドキュメントを開かせると、書き込みで止まるため。Issue #319） |
| 偽陽性 | 判定は常に理由付きにし、閾値は設定で調整可能に。最初から精度を求めず自分のリポジトリで育てる |
| n² 比較のコスト | 問題が出るまで最適化しない。出たら MinHash/LSH かブルームフィルタ |

---

## 未決事項

- **`--dry-run` は使わない**: 名前と衝突して誤解を生むため、確認系オプションが要る場合は別の語を当てる
