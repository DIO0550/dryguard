# 命名規約

`snake_case` / `CamelCase` などの綴りの流儀は **rustfmt と clippy が見る**ので、ここには書かない
（ツールが強制するものを規約に二重に書かない）。ここに書くのは、ツールが見られない部分だけ。

## 名前と実体を一致させる

**名前が約束することと、実際にやること・返すものを一致させる。**
名前を読んで想像した挙動と実装がずれていたら、名前が間違っている。

- **戻り値を名前に出す。** エラーの一覧を返すだけの関数を `validate_*` と名付けない
  （「検証して成否を返す」と読める）。返すものを名前に出して `chunk_errors_of`
- 探索していない関数に `find_*` を使わない
- **1 つのモジュール内で語彙を混在させない。** 内部だけ直して公開 API に古い名前を残さない

| NG | OK | 理由 |
|---|---|---|
| `validate_chunk(chunk)` | `chunk_errors_of(chunk)` | エラー一覧を返すだけで、成否は返さない |
| `find_domain(path)` | `domain_of(path)` | 何も探していない。パスから導いている |

## `And` を含む名前を作らない

`do_a_and_b` は、その関数が 2 つの振る舞いを持っている証拠。
**名前を工夫して押し込めるのではなく、処理を分ける。**
分けられないなら、2 つをまとめて表す 1 つの概念名を見つける。

## 条件を組んだ式に名前を付ける

`&&` / `||` で 2 つ以上の条件を組んだ式を `if` にそのまま置かない。
**何を判定しているのかを表す名前の変数に入れてから使う。**

```rust
// NG
if similarity > threshold && !domains_overlap && caller_domains.len() > 1 { ... }

// OK
let structurally_similar = similarity > threshold;
let domains_differ = !domains_overlap && caller_domains.len() > 1;
if structurally_similar && domains_differ { ... }
```

条件が 2 つ以上要る理由がコードから読み取れないなら、変数のそばに Why を残す。
単独の条件（`chunks.is_empty()` など）はそのまま置いてよい。

## 内容を表さない汎用語を使わない

`Info` / `Data` / `Detail` / `Manager` / `Helper` / `Util` は、何を指すのかを伝えない。

**名前が思いつかないのは、その型が 2 つの役割を抱き合わせているサイン**であることが多い。
改名で解決しようとする前に、役割を分けられないか確認する（分けた結果その型自体が不要になることもある）。

## このツールの語彙を固定する

**同じものをステージごとに違う名前で呼ばない。** `docs/dryguard-plan.md` が使っている語を出発点にする。

| 語 | 指すもの |
|---|---|
| `codebase` | スキャンの対象になるディレクトリツリー。`scan` が受け取る根の下 |
| `grammar` | ソースを読むのに使う tree-sitter の文法。拡張子で決まる（`.ts` / `.tsx` / `.mts` / `.cts` / `.rs` / `.java` / `.swift`） |
| `chunk` | 比較の単位。関数・メソッド・impl ブロック |
| `declared type identity` | Rust・Swift の具体的な型を、宣言のファイルと UTF-16 の位置で識別する比較用の綴り。局所名と独立し、Rust・Swift の識別子や正規化した型変数とは衝突しない。Swift の標準ライブラリのインタフェースはファイル名と位置で持つ。それ以外の sourcekit-lsp の生成インタフェースはファイル名と内容の一致を確認できた場合に一時ディレクトリを外し、宣言位置で比べる（`rules/architecture.md`）。Swift のパスで書いた型名（`IntBag.Element`）は末尾だけを置き換え、前の区切りは綴りのまま残す（末尾がプロトコルの `associatedtype` を指すと、別の型の 2 つが同じ場所になる）。ただし末尾が**ファイルの直下の型の宣言**へ辿れたとき（`Foundation.Date` / `Shop.Ledger`）は、前の区切りがモジュールに限られるので落とし、`X` と重ねる。モジュール名とは照合しない（`Foundation.Date` の宣言は再輸出元の `FoundationEssentials` にある）。標準ライブラリの宣言へ辿れた `Swift.X` も落とす（`syntax::swift_callable` の `qualifier_of`）。修飾を外すかどうかが宣言の位置づけに依存し、それを確認できない場合は `UnknownSwiftDeclarationScope` で測れないとする |
| `array length` | Rust の配列型の要素数。宣言側で評価した整数で比較し、定数名や未評価の式の綴りは比較に使わない |
| `array length correspondence` | ソースと hover の配列長の出現番号を持つ型構造が一致した組。出現の個数だけでは対応したと扱わない |
| `generic alias` | 型パラメータ（Rust では既定値も）と右辺を持ち、使用側の型引数を当てはめて展開する型エイリアス。Rust は `RustGenericAlias`、Swift はジェネリックな `typealias`（`SwiftOpenedType` が右辺を型パラメータの宣言の順の番号で持つ）。Swift は境界を使用側の要求として推論し、hover の綴りに出るかは未実測なので、境界を持つ宣言に型変数を当てる形は開かない |
| `enclosing type` | Swift のメンバー（メソッド・`init` / `deinit`）を直接囲む型（`extension` を含む）の、**型と `where` 節のソースの綴り**（`Wallet` / `Array<Int>` / `[Int]` / `Array where Element == Int`）。hover の綴りに出ないレシーバと `init` の値の型・レシーバの制約を足すのに使う（`Chunk::swift_enclosing_type`）。関数の本体の中の関数は持たない。**名前だけで持たない** — hover は extension の `where` を綴らず（sourcekit-lsp 6.4.2 で実測）、名前だけではレシーバが `Array<Int>` なのか `Array<Double>` なのかを言えない。`where` の述語は**関数自身の `trait bound` と別の集合**に入れ、左辺はレシーバからの相対の綴りで持つ（辿らない。レシーバを宣言まで辿ってあるので、同じ宣言なら同じ綴りは同じ型変数を指す。`Self.Element` と `Element` は重ねない）。右辺とメンバーの hover では、レシーバの宣言から確認できた型変数を宣言順で区別する。関数自身が同名の型変数を束縛した場合、関数内ではそちらを優先する。`Array<Int>` と `where Element == Int` は重ねない（特殊化を制約へ変換しない。偽陰性側）。型変数はチャンクに持たせず、型引数のないレシーバの definition から補う（別ファイルの拡張も同じ）。**Java の直接囲む型は名前と、メンバーが `static` か**を持つ（`Chunk::java_enclosing_type`）。jdtls の hover は `static` を綴らないので、インスタンスメソッドのレシーバとコンストラクタの値の型をここから足す（`syntax::java_callable`）。匿名クラス・enum 定数の本体のメンバーは持たない |
| `impl header` | Rust メソッドが直接所属する impl の本体より前のソース。対象型・型変数・境界・実装トレイトを、そのスコープのまま運ぶ |
| `accessor` | プロパティのように読み書きされるメンバーを実装する関数（`get` / `set`）。**チャンクとしては関数**だが、`hover` が返すのは**メンバーとしての型** |
| `test function` | Rust のテスト属性（パス末尾が `test`）付き関数、Java の宣言直下の `modifiers` にある注釈の名前（修飾付きも綴り全体）が `Test` で終わるメソッド（`@Test` / `@ParameterizedTest` / `@org.junit.Test`。`@TestFactory` は当たらず、`@BeforeTest` は当たる。型パラメータの後ろの注釈は見ない）、TypeScript / TSX の `describe` / `it` / `test`（`.only` / `.skip` を含む）の第2引数に直接書いたアロー関数・関数式、または Swift の `@Test`（Swift Testing。`@Testing.Test` も末尾で見る）付きの関数と、`XCTestCase`（末尾で見る）を直接継承したクラスまたはその `extension` に直接書いた引数を取らない `func test…`（XCTest）。callback 側の透過ラッパーは辿るが、spread で位置が確定しない形・別名・namespace・未知の修飾は残す。TS は呼び出し名のヒューリスティックで、同名の業務 API も対象。Swift の拡張先は非修飾の名前で、最上位の型宣言と照合する。別ファイルの場合は、走査範囲内の最寄りの SwiftPM マニフェスト（バージョン別も含む）の初期 `targets:` 配列の静的な配置で、両ファイルが同じ単一のテストターゲットに属すると確認できるときだけ照合する。`private` / `fileprivate` のクラスは宣言と同じファイル内でのみ照合する。所属不明の別ファイル・宣言が無い・同名の宣言が複数・間接継承・修飾付きの拡張先は残す。ビルド構成は評価しない。**`scan` / `check` は既定でチャンクにしない**（`--include-tests` で入れる）。ファイル名や囲むテストでは判定せず（XCTest の継承の確かめは印の一部で、囲むテストによる判定ではない）、印の付かないヘルパー・内部の関数は残す |
| `diff base` | `check --diff` が `diff target` と比べるリビジョン（既定は `HEAD`）。**範囲は取らない** — 行番号がチャンクを切り出す版を指さなくなる（`codebase::diff::DiffBase`） |
| `diff target` | `diff base` と比べる側。作業ツリー（既定）か index（`--staged`）。**変わった行の行番号はこの側の版を指し、切り出しと走査対象の宣言・参照位置の照合にもこの側の版を使う**（`codebase::diff::DiffTarget`。index の版は `codebase::index`） |
| `changed chunk` | `diff target` の側で `diff base` から変わった行を含む chunk。`check --diff` が比べる起点で、**少なくとも片方がこれである pair だけ**を比べる。作業ツリーと比べるときは追跡していないファイルの chunk はすべて当たる（index と比べるときは追跡していないファイルを読まない）。消しただけの変更は消した点を内側に含む chunk だけが当たる |
| `pair` | 比較する 2 つの chunk |
| `undersized chunk` | 正規化トークンが下限（`syntax::token` の `MINIMUM_TOKEN_COUNT`）に届かない chunk。**chunk ではある**が、`scan` / `check` は候補列挙に入れない（`compare` は名指しされれば比べる）。`test function` は**chunk にしない**ので別物 |
| `candidate pair` | 構造類似度が閾値に届いた pair。**両側とも `undersized chunk` でない**。`scan` / `check` が判定して出すのはこれだけ |
| `gram` | 構造類似度を測るときに突き合わせる、正規化トークンの並び 1 つ分 |
| `leaf divergence` | 正規化トークン列が**完全に一致する** 2 つのチャンクで、同じ位置の葉（名前・リテラル・子を持たない構文ノード）の綴りが違うこと。Swift の通常・複数行文字列と TypeScript / TSX の値のテンプレートリテラルでは、補間を確定できた区間をそれぞれ `\(…)`（式が複数なら `\(…, …)`）と `${…}` に綴り直して比べる。補間の中の名前は自分の位置で比べる。Swift の複数行の文字列（生文字列を含む）は、閉じる区切りの字下げを 2 行目以降の各行から外した綴りで比べ、外した綴りを違いとして出す（字下げの足りない行があるなど外せない形は書かれたとおり）。Java のテキストブロックは改行を LF に揃え、空白だけでない行と最終行の最小字下げ、各行末の空白を外した綴りで比べ、違いを出す。エスケープは値に直さず、区切りや開始行が不明な形、Unicode エスケープや補間の可能性がある形は原文で比べる。**チャンクが束縛した名前の一貫した付け替えと、チャンク自身のシグネチャに書かれた型は数えない**。列が揃わなければ比べない（`syntax::leaf_divergence`） |
| `divergent leaf` | `leaf divergence` の 1 組。同じ位置にあった両側の綴り |
| `signal` | 判定の材料。構造類似度・葉の綴りの違い・型シグネチャ・呼び出し先 / 呼び出し元・モジュール距離 |
| `verdict` | 判定の結果（`EXTRACT-CANDIDATE` / `DO-NOT-EXTRACT` / `REVIEW`） |
| `reason` | 判定を傾けた根拠 1 件。シグナルの値と、**それに当てた閾値**と、それが傾けた向きの組 |
| `lean` | シグナルが判定を傾けた向き（共通化する側 / しない側 / どちらでもない） |
| `schema version` | `--format json` の出力の形の版（最上位の `schema_version`）。**読む側が壊れる変更のときだけ上がる**整数で、キーの追加・開いた語彙への値の追加では上げない（`report::json::JSON_SCHEMA_VERSION`。線引きは `docs/json-output.md`） |
| `signal status` | シグナルの値が**測れた / 測れない / 尋ねていない**のどれか。`--format json` がこの語で出し、text は文に組み立てる |
| `explanation` | 根拠をどこまで出すか。`--explain` が切り替える。**尋ねなかったシグナル**と**当てた閾値**を出すかどうかで分かれる |
| `configured threshold` | 外から動かせる閾値。`--threshold` と `dryguard.toml` が決める 3 つ（構造類似度・依存先の重なり・呼び出し元ドメインの重なり）。**既定値は持たず**、指定が無いキーに何を当てるかは `classification` が決める |
| `domain` | ドメイン。ディレクトリ構造からの推定と `dryguard.toml` の宣言で決まる。**宣言に当たったファイルは宣言の名前、当たらなければすぐ上のディレクトリ** |
| `domain declaration` | `dryguard.toml` の `[domains]` の 1 行。ドメインの名前と、そのドメインに属するファイルを指すパスの glob |
| `declared domain` | ファイルが当たった `domain declaration` の名前。**名前の違う 2 つに当たったら決めない**（`AmbiguousDomain`） |
| `domain counts` | ドメインごとのファイルの件数。**向きを持たない** — `caller domain` と `callee domain` が中身として持つ |
| `import` | 依存の宣言。ソースに書かれた `import` / `export ... from` / `require` そのもの。Swift では `import_declaration`（`import Foundation` / `import struct Foundation.Date` / `@testable import`）。同じモジュールのファイルどうしは書かないので、Swift の重なりはフレームワーク単位の依存しか見ない。Java では `import_declaration`（`import java.util.List;` / `import java.util.*;` / `import static java.lang.Math.*;`）で、`package_declaration` は入らない。同じパッケージのクラスは書かずに使えるので、Java の重なりは別のパッケージへの依存しか見ない（同じパッケージの依存は `callee domain` が見るもので、jdtls に尋ねる） |
| `specifier` | 依存の宣言が依存先として書いている文字列（`from` の後ろ・`require` の引数。`"./pad"`。Swift はモジュールの綴りを要素ごとに読んで `.` で繋いだもの（`Foundation.Date`）で、種類の指定 `struct` / `func` は落とす。tree-sitter-swift が演算子の import（`import func Swift.+`）を構文エラーにするので、それは読めない宣言として測れない側へ倒す）。Java は名前を `identifier` ごとに読んで `.` で繋ぎ、ワイルドカードは末尾の `*`（`java.util.*`）。`import static` の `static` は落とす（`import static a.B.c` と `import a.B.c` は同じ指定子）。名前や `;` の欠けた宣言、tree-sitter-java が構文エラーにする `import module java.base;`（Java 25）、ファイルのどこかで `import` の字句が構文エラーに残った形は、読めない宣言としてファイルごと測れない側へ倒す。**解決前** |
| `module path` | 指定子を importer の位置から解決した依存先（`src/utils/pad`）。**解決後**。Swift はモジュールがファイルシステムに対応しないので importer の位置から解決せず、`.` を `/` にしてバッククォートを外した綴り（`Foundation/Date`）。Java もクラスパスが無いと解決できないので importer の位置から解決せず、`.` を `/` にした綴り（`java/util/List` / `java/util/*`） |
| `module distance` | 2 つのファイルを隔てているディレクトリの段数 |
| `module separation` | 2 つのファイルの隔たりのシグナル。どちらも宣言に当たらなければ `module distance`、どちらかが当たれば両側の `declared domain` |
| `frame` | LSP のストリーム上の 1 通分。`Content-Length` ヘッダと、それが数えた本文 |
| `payload` | frame の本文。JSON-RPC のメッセージ 1 通そのもの |
| `handshake` | `initialize` 要求 → 応答 → `initialized` 通知。ここまでで 1 つ |
| `index synchronization` | handshake の後、サーバの index を作り終えるまで待つこと（sourcekit-lsp の `workspace/synchronize`）。**handshake には含めない** — handshake の後の往復なので、そこで接続が閉じても握手中に閉じたとは名乗らない。待つかはサーバごとに決まる（`ServerLanguage::synchronizes_index`） |
| `session` | handshake（と、待つサーバでは `index synchronization`）を終えた接続。問い合わせを送れる状態。握手前は `client` |
| `project marker` | そのサーバがプロジェクトの根と見なすファイルの名前（TS は `tsconfig.json` / `jsconfig.json`、Rust は `Cargo.toml`、Swift は `Package.swift`、Java は `pom.xml` / `build.gradle` / `build.gradle.kts`）。言語ごとに決まる |
| `workspace root` | `initialize` でサーバに見せるディレクトリ |
| `state directory` | サーバが自分の状態（取り込んだプロジェクト・索引）を書くディレクトリ。jdtls の `-data`。**起動 1 回ごとに `Client::start` が一時ディレクトリの下に（Unix では持ち主だけが読み書きできる権限で）作り、`Client` が落ちるときに消す**（`lsp::state_directory`）。`ServerCommand` は渡すオプション名だけを持つ。`workspace` と呼ばない — `workspace root` は `initialize` でサーバに見せるディレクトリで、こちらはサーバの内側の作業場所 |
| `project root` | **ファイル 1 つずつ**について、そのディレクトリから上へ `project marker` を探した結果。`workspace root` と、**ファイルごとの印の有無**を持つ |
| `project membership` | そのファイルを、サーバがどのプロジェクトの一員として扱っているか。**サーバに尋ねた答え** |
| `document` | サーバに開かせるソースファイル 1 つ分。URI・`language id`・中身の組 |
| `language id` | LSP がサーバに伝える言語の名前（`typescript` / `typescriptreact` / `rust` / `java` / `swift`） |
| `hover` | ソースの 1 点を指して、そこにある名前の型を尋ねる問い合わせ |
| `type definition` | ソースの 1 点を指して、そこに書かれた型がどこで宣言されているかを尋ねる問い合わせ。**名前ではなく、その名前が指す型の宣言**を返す（Rust のエイリアスには空を返す） |
| `definition` | ソースの 1 点を指して、**そこに書かれた名前**がどこで宣言されているかを尋ねる問い合わせ。Rust の型名はこちらで辿る（TypeScript では輸入した名前が import 文へ戻るので使わない） |
| `implementation` | ソースの 1 点（trait パスの末尾の名前）を指して、その trait の impl を尋ねる問い合わせ。rust-analyzer は impl ごとに**対象型の範囲**を返し、全件を候補として持つ（先頭の 1 件に絞らない） |
| `impl candidate` | `implementation` が返した impl 1 つ。境界を持たず、**型変数に使用側の型（型変数か具体的な型）を当てはめるだけで**使用側の対象型・trait 引数と一致し、同じ位置の型名が同じ型（宣言元・確かめたプリミティブ・開いた右辺のどれか）を指すときだけ選ぶ（`syntax::rust_callable::RustImplCandidate`） |
| `capture` | 選んだ impl の関連型 RHS で、impl の型変数 1 つに使用側で代入するもの。使用側の impl の型変数か、使用側の具体的な型（使用側の impl の型変数を引数に取るテンプレート。`generic alias` と同じ型 `RustGenericAlias` で持つが、エイリアスの宣言ではない）のどちらか（`syntax::rust_callable::RustCapture`）。関連型 RHS の中の投影が開いた先では、外側の RHS の型パラメータの名前のまま綴る |
| `nested projection` | 対象が Self を含む投影になっている完全修飾形の投影（`<<Self as Show>::Item as Deep>::Out`）。内側が `closed spelling` に閉じたときだけ 2 段目の impl を選ぶ（`syntax::rust_callable::RustNestedProjection`） |
| `supertrait closure` | 実装している trait 自身と、そこから supertrait（境界と `where Self:` の述語）を辿って届く trait の集まり。trait impl の中の短縮形 `Self::Name` は、この中で読めた宣言のうち `Name` を宣言するものが definition の所有 trait だけのときにその impl を選ぶ（`syntax::rust_callable::RustTraitDeclaration` が宣言を読み、`semantics::resolved_type` の `supertrait_owner_of` が辿る） |
| `closed spelling` | 型変数にも Self にも依存しない解決の綴り。等しければ同じ型を指す（`RustTypeResolution::closed_spelling`）。`nested projection` の 2 段目は、型パラメータ・trait 引数・`'static` 以外のライフタイム・関数型を持たない impl の対象型の綴り（`RustImplCandidate::closed_target`）がこれと等しいものを選ぶ |
| `declaration site` | `type definition` / `definition` が返す宣言の場所。ファイルと、その中の 1 点 |
| `references` | ソースの 1 点を指して、そこにある名前を使っているところを尋ねる問い合わせ |
| `reference` | `references` が返す 1 件。**その名前を使っている側**のファイルの位置 |
| `caller domain` | 参照元が属する `domain`。Rust・Swift・Java のテストからの参照を下記の `reference` の規則で除き、ドメインごとの件数を持つ |
| `call hierarchy` | ソースの 1 点を指して、そこにある名前の呼び出し関係を尋ねる問い合わせ。**起点を取る要求と、向きを指定する要求の 2 往復で 1 つ** |
| `call hierarchy item` | `call hierarchy` の起点。`prepareCallHierarchy` が返し、**1 点につき 2 つ以上返ることがある** |
| `callee` | `outgoingCalls` が返す 1 件。**そのチャンクが呼んでいる側**のファイルの位置 |
| `callee domain` | 呼び出し先が属する `domain`。ドメインごとの件数を持つ |
| `progress` | サーバが自分で始めた作業（プロジェクトの読み込みなど）。作成の要求と、終わりの通知で挟まれる。`query progress` を含む |
| `query progress` | サーバが問い合わせに答えるために、その問い合わせのたびに自分で始める `progress`（jdtls の callHierarchy の `Background task`）。**始まりの通知の題で見分け**、題の一覧はサーバごとに決まる（`ServerLanguage::query_progress_titles`）。尋ねている間に始まって終わっても答えを捨てる理由にしないが、**動いている間は他の `progress` と同じく待ち、終わる前の答えは捨てる**。一覧に無い題は読み込みと同じく捨てる側へ倒れる |
| `silence limit` | サーバから何も届かないまま待つ上限。**要求ごとの合計時間ではなく、受け取った分を読み終えて待ち始めてから何も届かない時間**で数える。超えたサーバは kill し、以後は送らずに断る |
| `streaming limit` | 要求 1 本の応答・始まった作業の終わりを、通知を受け取りながら待つ合計の上限。**`silence limit` が捉えない、応答以外のもの（通知・サーバの要求）だけ、または 1 フレームの続きだけが少しずつ届き続けて終わらない形を有限にする安全網**で、待っているものでない 1 通を捌いた後と、フレームの途中で続きを受け取った後に確かめる（`lsp::framing` の `payload_of`）。フレームの途中で確かめるのは読み口から補充するたびなので、待っている応答・作業の終わりのフレームでも、上限を過ぎた後に 2 塊以上に分かれて届けば（上限の後に届き始めたものを含む）落とす。上限を過ぎてから戻るまでは、フレームの最初のバイトと続き 1 回分の受け取り（それぞれ `silence limit` まで）に収まる。`silence limit` の考え方（合計で切ると正常に遅いサーバを殺す）を覆さないよう、実測より桁違いに広く取る。尋ね直し（尋ねている間に始まって終わった `query progress` を除き、`progress` に触れた答えを捨てて尋ね直す）の全体ではなく、1 回の待ちごとに数える。超えたサーバは kill し、以後は送らずに断る（`lsp::connection` の `Connection::with_streaming_limit`）。語に `settle` を使わないのは、`progress` に触れない答えが得られることを指す「落ち着いた答え」（`settled_outcome_of`）とぶつかるため |
| `intake limit` | こちらが送ったものを、サーバが受け取らないまま待つ上限。`silence limit` の書き込み側で、**フレーム全体ではなく、書き込みの 1 塊（パイプのバッファより小さい）が受け取られないまま待つ時間**で数える。超えたサーバは kill し、書き口が以後の書き込みを待たずに断る（`lsp::child_input` の `IntakeLimitedWriter`） |
| `source position` | ファイルの中の 1 点。行と、**UTF-16 のコード単位で数えた**列 |
| `signature text` | hover に由来する型の綴り。Rust の配列長をソースから復元した後も含み、引数名・型変数名などの**型構造の正規化前**。Swift では引数の外部名（ラベル）と内部名の両方を含む（sourcekit-lsp は書かれたとおりに綴る）。Java ではパッケージで修飾したメソッド名と引数名を含み、`static` を含まない（jdtls 1.63.0 の `int shop.Total.total(List<Integer> items, double discount)`。`syntax::java_callable` が修飾を外して読む） |
| `type spelling` | 型 1 つ分の綴り。`signature text` を割った先の 1 つ（引数の型・戻り値の型・制約） |
| `type reference` | チャンクのシグネチャに書かれた型名 1 つ分と、その位置。**解決前** |
| `open` | 型名を宣言まで辿り、エイリアスの右辺の綴りを取ること |
| `resolved type` | その型名が指していた型の綴り。**解決後** |
| `traced type name` | シグネチャに書かれた型名 1 つを、宣言まで辿った結果。宣言の場所・開いた綴り・**完全修飾名**（Java の JDK の `java` パッケージの型。宣言の場所の代わりに jdtls の hover が返した `java.util.List` で同定する。`QualifiedTypeName`）・**開けなかった理由**のどれか |
| `untraced type name` | 比較に残る綴りに現れたのに、**その出現を辿った記録が無い**型名。尋ねる位置を作れなかったもので、**ソースに書かれていない**（推論された値の型・推論された引数の型の型名）か、書かれているのに**集める場所の一覧から漏れた**か、**どの出現が書かれていないかを言えない**か、**その出現に当たる記録が 2 つ以上ある**（Java の単純名に違う型の記録が当たる。`AmbiguousSimpleName`）かのどれか。**束縛された型変数は入らない** |
| `value type` | チャンクが受け渡しする値の型。関数・getter では戻り値の型、setter では引数の型。**`annotatable position` の 1 つ**で、省くと TypeScript が推論する（Swift の関数の戻り値は省くと `Void` に決まる。`init` / `deinit` は注釈できないので「書かれている」に数える） |
| `type annotation` | ソースが**その位置**に型注釈を書いたか（書かれている / 省かれている）。省かれていれば hover はそこに推論した型を綴るので、**その出現は尋ねていない** |
| `annotatable position` | チャンクの宣言が `type annotation` を省ける位置。**`value type` 1 つと、引数ごとに 1 つ**。TypeScript の引数は既定値を書くと省ける（Swift の引数は省けないので、いつも「書かれている」） |
| `value type annotation` | `value type` の位置の `type annotation` |
| `parameter annotation` | 引数 1 つ分の `type annotation`。**引数ごとに答えが違う** |
| `site-dependent spelling` | **型名にならないのに、指す先が書かれた場所で決まる**綴り（`typeof localValue` / `{ [key]: string }` / `import("./local").T` / `this`）。型名のノードにならないので、尋ねる位置そのものを作れない。**Rust では直接囲む impl で置換できない Self を数える**。Self を含む関連型は末尾の位置を尋ね、解決できなければその理由を出す。impl の対象型へ置換できた Self / レシーバ（関連型 RHS の Self を含む）と、展開できた関連型は数えない。**Swift では `Self` を数える**（プロトコルの拡張では採用する型ごとに違う） |
| `bound value name` | そのシグネチャの引数が束縛した値の名前。`typeof x` の `x` がこれなら、指す先は**書かれた場所ではなくシグネチャ**が決める。**比較に残る形には持ち込まない**（引数の名前は型を変えない） |
| `type structure` | `type spelling` を構文木から読んだ形。**書かれ方の違い**（括弧・引数名・タプルのラベル・共用体の並び）を落としてある。**Swift は引数のラベルを残し、内部名を落とす**（`syntax::swift_callable`）。省略形（`T?` / `[T]` / `[K: V]` / `()`）は、標準ライブラリを指すと辿れた名前の形と同じにする。`any P` は、メタタイプの基底の直下（`(any P).Type`）を除いて `P` と同じにする |
| `callable` | 呼べる型（関数型・構築型）1 つ分の `type structure`。型変数・引数・戻り値を持つ |
| `trait bound` | 型（多くは関数が束縛した型変数）に課された、満たすべきトレイト 1 つ。**左辺の型と境界 1 つの組**で持ち、inline と `where` の書き分け・`+` の並び・同じ左辺への述語の分け方を落としてある（`syntax::rust_callable`）。Swift の境界（プロトコルへの準拠と `==`）も同じ形で持ち、`P & Q` は 2 つの組に割る（`syntax::swift_callable`）。Java の型変数の境界（`<T extends A & B>`）も同じ形で持ち、`&` の並びを落とす（`syntax::java_callable`） |
| `spelled type` | `type structure` のうち、**分解せず綴りのまま持つ**もの。比較も綴りで行う |
| `chunk type` | チャンクが外から使われる形。呼べる型（`callable`）・読める型（getter）・書ける型（setter）のどれか |
| `type signature` | `chunk type` から引数名を落とし、型変数を出現順に付け替えた形。**正規化後**。Swift のレシーバの型変数は関数自身の型変数と区別し、宣言の順を保つ。Java のメソッド自身の型変数は宣言の順に付け替える（明示した型引数 `X.<A, B>f()` は宣言の順に当たる。`syntax::java_callable`） |
| `overload declaration` | 本体を持たない同名のシグネチャの宣言。実装と同じスコープに並ぶ |
| `overload count` | hover が綴りの末尾に付ける、**綴られていない**オーバーロードの本数の要約（`(+1 overload)`） |
| `overload set` | 1 つの名前が持つ `type signature` の並び。オーバーロードされていなければ 1 本（アクセサは常に 1 本）。**比較はこれで行う** |
| `unifiable` | 2 つの `overload set` が同じ型構造に重なること（単一化可能） |

`snippet` / `fragment` / `candidate`（chunk の意味で）/ `label`（verdict の意味で）は使わない。
**`candidate` が指すのはペアであって chunk ではない。** 例外は `impl candidate` で、
必ず `impl` を前に付けて、関連型を展開するために選ぶ impl を指す（ペアの意味では使わない）。

**`undersized chunk` の下限を `configured threshold` に入れない。** 判定に当てる閾値ではなく、
**比べる相手を決める線引き**で、`--explain` が出す「当てた閾値」にも現れない。外から動かせると、
`scan` と `compare` で同じ 2 つの扱いが変わる理由が設定ファイルにまで散る。

**`configured threshold` を、判定に当てる閾値の全部と混ぜない。** 当てる閾値には
ディレクトリの段数（`SEPARATE_DIRECTORY_STEPS`）と呼び出し先ドメインの重なりの下限
（`SHARED_CALLEE_DOMAINS_THRESHOLD`）も入るが、**そちらは外から動かせない**。
1 語で呼ぶと、設定ファイルからそれらを動かせるように読める。両者を合わせるのは
`classification` の `AppliedThresholds::of` だけ（`rules/architecture.md`「判定は
1 箇所にだけ置く」）。

**`configured threshold` に「書かれていたか」を持たせない。** `dryguard.toml` に
書かれていたかどうかは設定を読む側（`config`）の中だけの話で、**読み終えた時点で
当てる値が決まっている**。`Option` のまま判定へ渡すと、既定値を当てる場所が
`classification` の外にも作れてしまう。

**`reason` は文ではなく構造。** 「依存先ドメイン不一致」のような人が読む文は
`reason` を出力側が組み立てた結果で、`reason` そのものではない。文にしてから持つと、
**判定に効いた値と向きが文字列に埋もれて後段が読めない**（`--explain` が
シグナルごとの効き方を出せなくなる）。

**`signal status` に判定の答えを混ぜない。** 「測れた」と「重なった」は別の問いで、
`unifiable` を `signal status` に並べると**測れたかどうかを確かめるのにシグナルごとの
語彙が要る**（`--format json` の `status` に `unifiable` を並べない理由。
`report::json` の `type_signature_value_of`）。

**`explanation` を `reason` と混ぜない。** `reason` は判定を傾けた根拠 1 件そのもので、
`explanation` は**その根拠をどこまで出すか**。1 語で呼ぶと、判定が持つものと出力の指定が
同じ語になり、`--explain` を付けると根拠そのものが増えるように読める（増えるのは
**出す範囲**で、判定に効いた根拠は既定でも全部出ている）。

**`specifier` と `module path` を混ぜない。** どちらも文字列だが、解決前は
書いた人の位置に依存し、解決後は依存しない。同じ依存先が別の綴りで書かれるので、
**解決前のまま比べると共有している依存を「別物」と数える**（`ModulePath` を
newtype にしているのはこのため）。ファイル位置と名前による指定は種別も含めて比べ、
`./shared` の解決後の綴りが `shared` でも、パッケージの `shared` と同じ依存先にしない。

**`require` を `import` と別の語にしない。** 書き方は違うが、どちらも
`ModulePath`（解決後）へ畳んだ時点で同じ依存先を指す。別の語にすると集合も分かれ、
**同じ依存先を書き方の違いで別物と数える**ことになり、`specifier` と `module path` を
分けている理由（解決前の綴りのまま比べない）とぶつかる。TypeScript の import-equals 形式
（`import dep = require("./dep")`）も同じ扱いにする。

**Why not（`dependency` のような上位語を足して 3 語にする）**: `import` が指す範囲を
狭いまま残すと、`ImportSet` / `ImportOverlap` / `--explain` の見出しがどちらの語に
属するのかを 1 つずつ決め直すことになる。語を増やす前に既にある語で言えないかを
先に確かめる（この節の最後）。

**`frame` と `payload` を混ぜない。** 区切りを付ける側（`lsp::framing`）と中身を読む側
（`lsp::message`）はモジュールが別で、**失敗の直し先も別**（`Content-Length` が壊れているのと、
JSON が壊れているのは違う話）。1 語で呼ぶと、どちらの層で落ちたのかがエラーの名前から消える。

**`leaf divergence` を差し込み・`type spelling` の語で呼ばない。** 「差し込み（substitution）」は
エイリアスの右辺を綴りに入れる操作（TS は `syntax::type_spelling`、Rust は `syntax::rust_callable`）、`spelling` を含む語は型の綴りを
指している。葉の綴りの違いは**シグネチャの型を見ない**ので、同じ語で呼ぶと型シグネチャの側の話に読める。

**`leaf divergence` にチャンク自身のシグネチャの型を数えない。** そこは型シグネチャ（Stage 2）が
見る。綴りで比べると、エイリアスと右辺のように**同じ型を指す別の綴り**が違いに見え、
型シグネチャが単一化可能と答えたペアを綴りで覆す（下の「`type reference` と `resolved type` を
混ぜない」と同じ理由）。**本体の中の型名は数える** — `Vec::<u8>::new()` と
`VecDeque::<u8>::new()` は、Stage 2 が見ない位置で違う相手を使っている。
**Java も同じく外す**（型シグネチャは `syntax::java_callable` が読む）。型の違いを見るのは
型シグネチャの側で、綴りの違いに数えると同じ違いを 2 つのシグナルで二重に数える。

**外す範囲は構文の位置（引数の型・戻り値の型・型引数・`where` 節・Java の `throws`）で決め、型名の種別で決めない。**
種別の一覧で外すと、一覧から漏れた式の位置の型名（turbofish・`as`・修飾されたパス）が
比べない側＝偽の `EXTRACT-CANDIDATE` の側へ倒れる（`rules/coding.md`「列挙で判定を組むときは、
漏れの倒れる向きを選ぶ」）。位置の一覧から漏れた形は比べる側へ倒れ、REVIEW が増えるだけ。

**`leaf divergence` の束縛は、スコープを辿らずに綴りで引く。** 束縛より後に現れた同じ綴りの
外の名前は付け替えとして許す（**束縛より前の出現は外の名前として比べる**）。束縛として扱う葉は
`identifier` / `type_identifier` / `simple_identifier`（Swift）に限り、**パスの要素とフィールド
（`x.foo` / `Request { hover }`）・Swift の `.` の直後のメンバー（`self.rate` / `.low`）・
引数・呼び出し・タプル・パターンのラベル（`to x: Int` の `to` / `g(to: a)` / `(x: 1)` /
`(x: Int)` / `case .pt(low: let a)`）は束縛と同じ綴りでも比べる**。Swift の束縛は `let` / `var` の
文脈（`case` の無い `for` を含む）の名前と、ラベルを書いた引数の内部名・クロージャの引数・
型変数に限る。`if let rate {` の短縮形・`let` の無いパターン（`case .none:` / `if case low = v` /
`catch low`）・ラベルを書かない引数（`func f(x: Int)`）は、付け替えると読む値・比べる相手・
呼び出しのラベルが変わるので束縛に入れない。
Java はフィールドとメソッドの名前も `identifier` なので、**種別ではなく並びと位置**で外す。
`this.rate` / `data.size()` は Swift のメンバーと同じ `.` の直後の判定、修飾の無い `size()` と
注釈の要素名は `syntax::leaf_divergence` の `OUTSIDE_NAME_FIELDS`、`data::size` は `::` より後ろの位置。Java の束縛は宣言の `name` の位置の名前で、
メソッド・コンストラクタの名前は入れない（匿名クラスのメソッドはメンバーで、付け替えると上書きする相手が変わる）。
束縛の形は許可リストで集めるので、一覧から漏れた形は「違う」側へ倒れる
（`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」）。

**`signature text` と `type signature` を混ぜない。** どちらも 1 つの関数の型を指すが、
綴りは書いた人の付けた引数名と型変数名に依存し、正規化後は依存しない。**綴りのまま比べると、
引数名が違うだけのペアが別物になる**（`specifier` と `module path` を分けているのと同じ形）。
サーバが返す綴りには宣言形（`function decl(a: string): number`）と値形
（`const arrow: (a: string) => number`）があり、**同じ型でも書かれ方が 2 通りある**。
綴り側を `SignatureText` の newtype にしているのはこのため（`ModulePath` と同じ形）。

**`signature text` と `type spelling` を混ぜない。** どちらも綴りだが、`signature text` は
1 つの関数の型全体で、接頭辞（`(method)` / `constructor`）が付くことがあり**型としては読めない**。
`type spelling` は型 1 つ分なので、**型として構文解析できる**。差し込みが型名の位置を
構文木で決められるのは後者だけ（`syntax::type_spelling`）。

**`type spelling` と `type structure` を混ぜない。** どちらも型 1 つ分を指すが、綴りは
書いた人の書き方に依存し、構造は依存しない。**同じ型に 2 通り以上の綴りがある**
（`string | number` と `number | string`、`(string | number) | null` と
`string | number | null`、`[left: string]` と `[string]`）ので、**綴りの一致で比べると
書かれ方の違いが型の違いに見える**（`specifier` と `module path` を分けているのと同じ形）。
畳んだり切ったりで落とそうとすると**書かれ方の一覧を持つ**ことになるので、
構文木から読み直す側を別の語で呼ぶ。

**共用体の並びは、相手の並べ替えを試して落とす。** 型変数の番号は出現順に振るので、
書かれた並びのままでは**相手をまたいで番号の付き方が変わり**、同じ型が別の構造のまま残る
（`<V, A>(acc: V | A) => A` と `<V, A>(acc: A | V) => A`）。相手の並べ替えを試して
**正規化した形の最小を採る**ことで、番号の付き方を書かれた並びから切り離す
（`syntax::type_structure` の `searched_normal_form`）。

**ただし組み合わせには上限があり、超えたら書かれた並びのまま比べる。** 数えるのは
**番号を割り当てる相手だけ**なので、リテラルやキーワードだけの共用体は上限を食わない。
倒れる向きは偽陰性で、上限を超えるかは構造から決まるので、**同じ型の 2 つは必ず揃って
超えるか超えないか**になる（片方だけ探索されて食い違うことは起きない）。

**`trait bound` を並びや書き場所で持たない。** rust-analyzer の hover は inline の境界を
`where` へ寄せて返すが、`+` の並びと、同じ型変数への述語の分け方は**書かれたとおりに残す**
（rust-analyzer 1.94.1 で実測: `T: Display + Clone` と `T: Clone + Display` は別の綴りで返る）。
どれも同じ要求の書き分けなので、綴りのまま比べると**同じ境界の 2 つが単一化不能に出る**。
境界を落とすと、要求している能力の違う 2 つ（`T: Display` と `T: Serialize`）が単一化可能に出る。

**Swift の引数のラベルを `type structure` に残す。** `func move(to x: Int)` の `to` は
呼び出しの綴り（`move(to: 1)`）の一部で、`_` で消せる。落とすと**ラベルだけ違う 2 つが単一化可能に出る**が、
呼び出し側は綴りを書き換えない限り差し替えられない（偽陽性）。内部名は本体の中でだけ意味を持つので
落とす（TypeScript・Rust の引数名と同じ）。外部名を書かなければ内部名がそのままラベルになるので、
`f(x: Int)` と `f(x y: Int)` は重なり、`f(_ x: Int)` とは重ならない。**関数型の引数の名前は落とす** —
Swift の関数型はラベルを持てない（`(_ x: Int) -> Int` の `x` は書き手の覚え書き）。

**Swift の省略形を、名前で書いた形と同じにするのは標準ライブラリを指すと辿れたときだけ。**
`Optional` / `Array` / `Dictionary` / `Void` は予約語ではなく、利用者のモジュールが宣言し直せる。
名前の綴りだけで省略形と重ねると、宣言し直した `Optional<Int>` と `Int?` が単一化可能に出る。

**ライフタイムは `'static` を除いて落とす。** 省略した綴り（`fn(x: &str) -> &str`）と
書いた綴り（`fn<'a>(x: &'a str) -> &'a str`）は同じシグネチャだが、hover は書かれたとおりに
返すので、含めて比べると**省略規則を読み解かない限り同じ型が単一化不能に出る**。
`'static` は型変数ではなく具体的な寿命で、受け付ける値が変わるので残す。

**Why not（ライフタイムを型変数と同じく出現順に付け替えて残す）**: 上の省略との食い違いが
解けない。落とした結果、**ライフタイムの結び付けだけが違う 2 つは単一化可能に出る**が、
その違いはどちらの引数を返すかという本体の違いとして構造類似度の側に出る。

**`spelled type` を「分解できなかった型」と呼ばない。** 分解しないのは判断であって
失敗ではなく、**綴りで比べれば答えは出る**（同じ綴りなら重なる）。「取れなかった」
（`rules/architecture.md`）と 1 語で呼ぶと、シグナルを落とすべきかどうかが言えなくなる。

**`accessor` を、関数を持つプロパティと混ぜない。** どちらも `名前: 型` の綴りが返り、
その型が関数型なら綴りは見分けが付かない（`(getter) C.handler: (a: string) => void` と
`(property) C.handler: (a: string) => void`）。だが**チャンクが別物**で、後者のチャンクは
アロー関数自身なのでメンバーの型がそのままチャンクの型になり、前者のチャンクは
アクセサ関数なので**1 段ずれる**（`get value(): T` の呼べる型は `() => T`）。
1 語で呼ぶと、綴りを割って読んでよいかが言えなくなり、**関数型を持つアクセサが
同じ引数のメソッドと単一化可能に出る**（偽陽性）。

**読める型と書ける型を混ぜない。** どちらもメンバーとしての型の綴りで、同じメンバーに
対で書かれていても hover はそれぞれ `(getter)` / `(setter)` を返す（`(property)` に
畳まれない。typescript-language-server 6.0.0 で実測）。だが `o.value` と `o.value = x` は
**差し替えられない**ので、1 語で呼ぶと**同じ型の getter と setter が単一化可能に出る**
（偽陽性）。綴りからは同じメンバーの対かどうかも分からないので、別のメンバーの読みと
書きまで重なる。

**見分けるのは接頭辞で、割る前に行う。** 割った後では、掴まれた括弧組が
プロパティの型のほうになっていて手遅れになる。接頭辞の一覧（`(getter)` / `(setter)`）は
**増えない**ので、`rules/coding.md`「列挙で判定を組むときは、漏れの倒れる向きを選ぶ」が
前提にしている「一覧は文法が持つ形の数だけ増え続ける」に当たらない
（`signature_kind_of` が `constructor` / `new` の 2 つだけを見ているのと同じ形）。

**`type signature` と `overload set` を混ぜない。** hover が綴るのは**呼べる型のうち
1 本だけ**で、残りは `overload count` に畳まれる。1 本を比較の単位にすると、
**表示された 1 本が同じで隠れている側が違う 2 つを単一化可能と答える**（偽陽性）。
`is_unifiable_with` を持つのは `overload set` の側だけにして、1 本だけを比べる呼び出しを
書けなくしておく。

**`overload set` の並びを落とさない。** TypeScript のオーバーロード解決は書かれた順に
突き合わせて最初に合ったものを採るので、**並べ替えると同じ呼び出しが別のシグネチャへ
解決する**。引数名や型変数名（正規化で消す、書いた人の都合）とは違い、**並びは型の一部**。

**これは `overload declaration` の並びだけの話ではない。** 交差型が並べる呼べる型も
オーバーロードの並びになるので、**`type structure` でも交差型の並びは落とさない**
（`tsc 5.9.3` で実測: `Wide & Narrow` と `Narrow & Wide` は同じ引数に別の型を返す）。
共用体は並べ替えてよい（同じ実測で、どちらの順でも同じ型を返す）。

**呼べる型を含む交差型だけ並べ替えない、としない。** 呼び出しの形を持つかは、
綴りのまま持つ側（`spelled type` のオブジェクト型に書かれた呼び出しシグネチャ）や
開けなかった型名からは決められない。**一覧から漏れた形が偽陽性へ倒れる**ので、
交差型はすべて並べ替えない側へ寄せる（`rules/coding.md`「列挙で判定を組むときは、
漏れの倒れる向きを選ぶ」）。

**`overload count` と `overload declaration` を混ぜない。** 前者は**サーバが数えた本数**、
後者は**構文木から見つけた宣言**。1 語で呼ぶと、揃っているか確かめずに集合を比べてよいかが
言えなくなる（`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」）。
2 つを突き合わせて食い違えば測れないにする。

**`type reference` と `resolved type` を混ぜない。** どちらも型を指す綴りだが、
書かれた型名は**書いた人の位置に依存する**（輸入した `Amount` は、どのファイルの `Amount` かを
綴りだけでは言えない）。**綴りのまま比べると、同じ型を指す `Amount` と `number` が別物になる**
（`specifier` と `module path` を分けているのと同じ形）。集めるのは `syntax`、
解決するのは `semantics` と、持ち場も分かれる。

**開けなかった型名を、エイリアスでなかった型名と混ぜない。** どちらも `resolved type` を
持たないが、前者は**確かめられていない**、後者は**開く先が無いというサーバの答え**。
1 語で呼ぶと、綴りのまま比べた結果を答えとして出してよいかが言えなくなる
（`rules/architecture.md`「どこまでを「取れなかった」に数えるか」）。

**`untraced type name` と `unopened`（開けなかった型名）を混ぜない。** どちらも
比較に残る綴りに現れて「測れない」へ倒れるが、**利用者が次にすることが違う**。
開けなかったのはサーバやファイルの側の話（サーバを替える / そのファイルを読めるようにする）で、
尋ねていないのは**対象のコードか dryguard の側**の話。
1 語で呼ぶと、`--explain` を読んだ利用者が直す先を選べなくなる
（`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」と同じ形）。

**`untraced type name` の 4 通りを混ぜない。** `type annotation` を省いたのと、
辿った記録が無いことしか言えないのと、**どの出現が書かれていないかを言えない**のとでは、
**言い切れることが違う**。1 つ目は注釈が無いことを構文木から確かめてあるので
「注釈を書くと辿れる」と出してよいが、2 つ目は**書かれているのに集め損ねただけかもしれない**
（集める場所の一覧は TypeScript の文法が持つ形の数だけ増え続ける）。1 語で呼ぶと、
**注釈を書いてある利用者に「書かれていない」と出す**ことになる
（`semantics::type_signature` の `UntracedReason`）。

**4 つ目は、比較に残る型名に辿った記録が 2 つ以上当たる形（Java だけ）。** jdtls はメソッドの綴りで
修飾名で書いた型も単純名で綴るので、単純名の `Date` と修飾名の `java.sql.Date` が並ぶと `Date` の出現が
どちらを指すかを言えない。型名は書かれていて記録もあるので、2 つ目の文（集め損ねた）を出すと別の直し先を案内する。

**3 つ目は、ソースの引数の数と hover の綴りの引数の数が揃わなかった形。** 出どころを
出現ごとに持てるのは**添字で対応が取れるあいだだけ**なので、揃わなければ引数の位置すべてを
省かれた扱いへ倒す（偽陰性側）。**どの引数が省いたのかを言えない**ので、1 つ目の文を
そのまま出すと同じ嘘の案内になる。

**1 つ目を引数の位置で出すのは、辿った記録がある綴りに限る。** 引数の型は**チャンクの外に
書かれた注釈**から来ることがある（名前付き関数式が代入先の注釈から受け取る形）ので、
記録が 1 つも無いときは 2 つ目を先に出す（`rules/architecture.md`
「どこまでを「取れなかった」に数えるか」）。

**語は増やさない。** どれも `type annotation` と `traced type name` で言えるので、
新しい語ではなく `untraced type name` の内訳として置く（この節の最後）。

**`site-dependent spelling` を `untraced type name` と混ぜない。** どちらも比較に残る綴りに
現れて「測れない」へ倒れるが、**利用者が次にすることが違う**。尋ねていない型名は
**型名ではある**ので注釈を書けば位置ができうるが、場所に依存する綴りは**型名ですらない**ので、
注釈を書くだけでは位置ができない。1 語で呼ぶと、注釈を書いた利用者が同じ「測れない」で
戻ってくる（`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」と同じ形）。

**ただし `site-dependent spelling` の側に共通の直し先は無い。** `typeof localValue` なら
その型に名前を付けられるが、**`this` 型は囲むクラスの外へ出せない**（型エイリアスに移せず、
クラス名に置き換えると部分型での振る舞いが変わる）。`--explain` が理由だけを出して
直し先を出さないのはこのため（`report::type_signature_text_of`）。

**引数を指す `typeof x` は、`site-dependent spelling` に数えない。** 指す先がそのシグネチャの
中で決まるので、定義の後半（「書かれた場所で決まる」）に当たらない。**束縛された型変数を
`untraced type name` に数えないのと同じ線**（`rules/architecture.md`
「どこまでを「取れなかった」に数えるか」）。束縛を運ぶのは `syntax::type_structure` の
`Callable::bound_value_names` で、**内側へだけ届く** — 兄弟へ漏らすと、
`((x: string) => void) & typeof x` の末尾（外の値を指す）まで束縛された名前に見える（偽陽性）。

**それでも引数名が違うだけの 2 つは重ならない。** `(x: string) => typeof x` と
`(y: string) => typeof y` は `spelled type` として綴りのまま残るので、綴りで比べる限り別物。
倒れる向きは偽陰性で、閉じるには綴りのまま持つ部分の中の値の名前も付け替えることになる
（Issue #192 がスコープ外と決めた）。

**`site-dependent spelling` を `spelled type` と混ぜない。** どちらも分解せず綴りのまま持つが、
`spelled type` は**綴りで比べれば答えが出る**（同じ綴りなら重なる）のに対し、こちらは
**綴りが一致しても同じ型とは限らない**。1 語で呼ぶと、綴りで比べてよいかが言えなくなる。

**`untraced type name` は型名 1 つではなく出現 1 つを指す。** 同じ綴りが 1 つのシグネチャに
2 回現れ、片方だけが書かれていることがある（`function build(a: Amount): Amount` の戻り値の
注釈を省いた形）。型名を単位にすると、**書かれていない出現が書かれた出現の記録に乗る**
（`rules/architecture.md`「どこまでを「取れなかった」に数えるか」）。

**`value type` を「戻り値の型」と呼ばない。** 関数と getter では戻り値だが、setter では
**引数の型**が hover の綴りになる。1 語で「戻り値」と呼ぶと、**戻り値を注釈できない
setter がまとめて「注釈が無い」側へ落ちる**（コンストラクタも同じ形だが、あちらは
囲むクラスの宣言が綴りを書いているので「書かれている」側）。

**`value type annotation` と `parameter annotation` を混ぜない。** どちらも
`annotatable position` の `type annotation` だが、**値の型はチャンクにつき 1 つ、引数は
引数ごとに答えが違う**。1 つに畳むと、**既定値つきの引数が 1 つあるだけで、注釈を書いてある
引数と戻り値までまとめて測れない側へ落ちる**（Issue #200 の案 1。実コーパスで
`Normalized` を 4 件失い、塞げたのは 0 件）。

**引数だけは添字で出現を突き合わせられる。** `Callable::parameters` もソースの引数リストも
順序を持つので、**どの出現が書かれていないか**を位置で言える。戻り値・型引数にこの鍵は無い
（`rules/architecture.md`「どこまでを「取れなかった」に数えるか」）。

**`value type annotation` を `type reference` と混ぜない。** どちらもソースに書かれた注釈の
話だが、前者は**その位置に注釈が在るか**（型名を 1 つも持たない `: void` でも「書かれている」）、
後者は**その注釈に書かれた型名と、尋ねる位置**。1 語で呼ぶと、注釈は在るのに型名が
1 つも無いシグネチャを「尋ねていない」側へ倒すことになる。

**束縛された型変数を `untraced type name` に数えない。** 記録が無いのは同じだが、
型変数は**辿る相手が居ない**（そのシグネチャの中でだけ意味を持つ）。数えると
**ジェネリック関数がまとめて測れない側へ落ちる**（`rules/architecture.md`
「どこまでを「取れなかった」に数えるか」）。ただし**外側のスコープが束縛した型変数は数える** —
そのシグネチャからは辿れないので、落とすと別のファイルの同じ綴りと重なる。
例外は Rust の直接囲む impl のヘッダーと、Swift のレシーバの宣言位置で確認した型変数。
いずれもメソッド自身と別の名前空間で束縛を残す。

**`module separation` を `module distance` と呼ばない。** 宣言で比べたときは段数が無い。
1 語で呼ぶと、宣言した 2 つのドメインの間に「何段」があるように読め、`--explain` が
**当てていない段数の閾値**を出してよいかが言えなくなる（`report` は宣言で比べたときに
段数の閾値を出さない）。**出力のシグナル名（`module-distance`）は据え置く** —
シグナルの行としては同じもので、変えると JSON を読む側の分岐が名前で割れる。

**`declared domain` とディレクトリのドメインを同じ綴りで比べない。** 宣言に当たらなかった
ファイルが `billing/` に置かれていても、宣言した `billing` とは別のドメイン。宣言を書いた人は
そのファイルを宣言に含めていない（`semantics::domain::Domain` が 2 つのバリアントに分けている）。

**`module distance` と `caller domain` を混ぜない。** どちらもディレクトリで測るが、
前者は**そのチャンク自身がどこに置かれているか**、後者は**実際に誰が使っているか**。
片方が `utils/` に置かれていても、呼び出し元が 1 つのドメインに偏っていれば
「そのドメインのもの」と言える。**置き場所の代理指標を、使われ方の観測で置き換えない**
（重ねる。`docs/dryguard-plan.md`「Phase 0 のディレクトリ距離との関係」）。

**`callee` と `reference` を混ぜない。** どちらも 1 点を指して尋ねた結果のファイルの位置だが、
**向きが逆**（呼んでいる側と呼ばれている側）。1 語で呼ぶと、呼び出し元の分布と呼び出し先の
分布が同じ集合に混ざり、**誰が使っているか**と**何に依存しているか**を取り違える
（`docs/dryguard-plan.md`「Stage 3: 分類」のシグナル表は 2 行に分けている）。

**`reference` はファイルパスだけでなく開始位置まで持つ。** 同じファイルの本番参照と
テスト参照を分けるため。Rust は `#[test]`（末尾が `test` の scoped 属性も含む）関数、
単純な `#[cfg(test)]` を付けた項目、および `#![cfg(test)]` のあるファイル・本体の範囲を除く。
ネストしたヘルパーも範囲に入る。Swift は位置を見ず、XCTest / Testing を import するファイル
（`syntax::swift_test_source`）と、マニフェストから SwiftPM のテストターゲットと確認できた
ファイル（`syntax::swift_package`）の参照を除く。Java は最寄りのプロジェクト直下の
`src/test/java` 以下からの参照をヘルパーも含めて除く。ファイル名や注釈では判別しない。候補列挙の
`test function` 除外とは別で、`--include-tests` でも参照の数え方は変わらない。複合 cfg・cfg_attr・
他ファイルの mod 宣言からの cfg 伝播・マクロ展開・TypeScript のテスト参照の判別は行わない。

**`caller domain` と `callee domain` を 1 つの型で持たない。** どちらも
`domain counts`（ドメインごとの件数）を中身に持つが、**向きが逆**なので、1 つの型にすると
**呼び出し元集合と呼び出し先集合を突き合わせる呼び出しが書けてしまう**
（`rules/coding.md`「不正な状態を型で表現できなくする」）。中身を共有しても、
`jaccard` が `&Self` を取る限り取り違えはコンパイルで落ちる。**中身のほうを両側に並べない** —
`jaccard` には「件数では重み付けしない」という判定の材料の作り方が埋まっており、
2 箇所に置くと片方だけ直したときに呼び出し元と呼び出し先で数え方が食い違う。

**`callee` を `import` と混ぜない。** どちらも依存先を指すが、`import` は**ファイル単位**の
宣言で、`callee` は**そのチャンクが実際に呼んでいるもの**。同じファイルに複数ドメインの
`import` があると、`import` だけではチャンクごとの依存先を分けられない（Issue #30）。

**`call hierarchy item` を `callee` と混ぜない。** 前者は**尋ねるための起点**、後者は
**尋ねた答え**。1 語で呼ぶと、起点が 2 つ返ったこと（どれを起点にするか決められない）と、
呼び出し先が 2 件返ったこと（答えが 2 件）が同じ形に見える。

**`workspace root` と `project root` を混ぜない。** サーバに渡すのはどちらも 1 つの
ディレクトリだが、後者は**ファイルごとの印の有無を一緒に持つ**。印の下に無いファイルでは
根をどれだけ広げても参照元が揃わないので、根だけを渡すと**揃っているか確かめられないことが
後段に伝わらない**（`rules/architecture.md`「取れなかったシグナルを既定値で埋めない」）。

**`project root` と `project membership` を混ぜない。** どちらも「そのファイルがプロジェクトに
属しているか」を言うが、前者は**印が在るかを綴りだけで決めた**もの、後者は**サーバに尋ねた答え**。
印のファイルは `files` / `include` / `exclude` で範囲を絞れるので、**印の下にあることは
一員であることを意味しない**。1 語で呼ぶと、範囲から外れたファイルの参照元を
「揃った」と受け取ってよいかが言えなくなる（`rules/architecture.md`
「取れなかったシグナルを既定値で埋めない」）。

**印の有無を走査全体で 1 つにまとめない。** 根は 1 つしか渡せないが、印の下にあるかは
ファイルごとに違う。1 つにまとめると、`scan` で印の外のファイルが 1 つ混じっただけで、
**両側とも印の下にあるペアまで参照元を落とす**。

**`project marker` は `grammar` / `language id` と同じ形の情報。** 言語ごとに決まる綴りで、
**綴りを決めている相手が別**（印は LSP サーバ、`grammar` は tree-sitter のクレート）。
拡張子の一覧を `Grammar` が持つのと同じく、印の一覧は `ServerCommand` が 1 箇所で持つ。

**`grammar` と `language id` を混ぜない。** どちらも拡張子で決まるが、`grammar` は
tree-sitter がソースを読むための文法、`language id` は LSP サーバに言語を伝える綴りで、
**綴りを決めているのが別の相手**（前者は tree-sitter のクレート、後者は LSP）。
拡張子の一覧そのものは `Grammar` が 1 箇所で持ち、`language id` はそこから導く。

**語を増やすときは、既にある語で言えないかを先に確かめる。**
新しい語を足したら、この表にも足す。

## `create` / `new` / `from_*` の使い分け

- **`new`**: 引数がその値の材料であるとき（`Location::new(path, line)`）
- **`from_*`**: 別の表現から作り直すとき。変換元を名前に出す（`Chunk::from_node`）
- 判定は `is_*` / `has_*`、変換は `to_*` / `into_*`（Rust の慣習に従う）
- **複数をまとめて返すものは `<返すもの>_of`**（`chunk_errors_of` / `tokens_of`）

## `collect` を名前に使わない

**自前の関数・型の名前に `collect` / `Collection` を入れない。** 代わりに
`<返すもの>_of` で、**返すものを名前に出す**（`Iterator::collect` の呼び出しは対象外）。

**Why**: Rust では `collect` が `Iterator::collect`（イテレータを別のコレクションへ集約する）と
強く結びついている。自前の関数に付けると、読む側が標準のそれと同じ操作を想像する。

**Why not（「集める」関数には使ってよい、としない）**: 「集めている」かどうかは
**呼ぶ側から見えない実装の手順**で、名前が伝えるべき「何が返るか」を押しのける。
実際 `collect_chunks` は 2 箇所から集めていたが、呼ぶ側が知りたいのは
**チャンクの組が返ること**だった。
