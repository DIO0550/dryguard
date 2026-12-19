# アーキテクチャ規約

**このファイルは dryguard 固有の構造規約。** 言語共通の Rust 規約は d-market-rust の
`rust-rules-plugin` が持つ（`AGENTS.md`「規約の持ち場」）。

## 3 ステージのパイプライン

```
config(設定の読み取り)
  ↓
cli → pipeline → classification(分類) → semantics(意味情報収集) → syntax(候補抽出)
        ↓  ↓                                    ↓
        │ codebase(走査対象の収集)              lsp(外部プロセスとの境界)
       report(text / JSON 化)
```

| モジュール | 責務 | 持たないもの | 計画での呼び名 |
|---|---|---|---|
| `cli` | 引数の受け口と値の解釈 | 判定・I/O の手順 | — |
| `config` | `dryguard.toml` を読んで、外から動かせる閾値とドメインの宣言にする | 判定・**既定値**・宣言の照合 | — |
| `pipeline` | ステージを呼ぶ順序・各段で共有する読み元の選択 | 判定・チャンク化 | — |
| `codebase` | 走査対象のファイルを集めて読む（作業ツリーか index）・git の差分から変わった行を集める | 判定・チャンク化・順序 | — |
| `syntax` | チャンク化・AST 正規化・類似度・import 収集 | 判定 | Stage 1 |
| `semantics` | LSP への問い合わせと応答の正規化 | 判定 | Stage 2 |
| `classification` | シグナルの統合と判定・理由の組み立て | I/O・LSP の呼び出し | Stage 3 |
| `report` | 判定と根拠を、人が読む text とエージェントが読む JSON にする | 判定・シグナルの再計算 | — |
| `lsp` | 子プロセスの起動と JSON-RPC | 複数ステージにまたがる手順 | — |

**モジュールは段の番号ではなく責務で呼ぶ。** `stage1` は「パイプラインのどこにいるか」しか
言っておらず、何をするモジュールなのかを伝えない（`rules/naming.md`「内容を表さない
汎用語を使わない」と同じ形）。`syntax` と `semantics` を分けた名前にしておくと、
**このツールの主張（構文が似ていることと意味が同じことは別物）がモジュールの分かれ目に出る。**

**Why not（`structure` / `candidates`）**: 「構造類似度」というシグナル名、
「候補ペア」という値と、それぞれモジュール名が競合する。

計画（`docs/dryguard-plan.md`）と Issue が使う「Stage 1 / 2 / 3」は**段を指す呼び名として残す**。
どちらから来た読者も辿れるよう、対応は上の表で引く。

## 依存方向のルール（必須要件）

- **`syntax` は `semantics` / `classification` を知らない。** 知った時点で
  「LSP 無しでも動く」が壊れる。Phase 0 が LSP を飛ばして成立しているのはこの分離があるため
- **`classification` は `lsp` を直接触らない。** 意味情報は**シグナルとして受け取る**。
  LSP が使えない環境でも判定できる形を保つ
- **`pipeline` が `codebase::SourceTree` を選び、切り出しと意味情報の収集に同じ版を渡す。**
  `semantics` は宣言と参照元の読み取りを受け取った `SourceTree` に委ねる。
  `semantics` から `pipeline` へ依存せず、git の操作も持たない。
  `--staged` で作業ツリーと異なるファイルを先に開かせる順序は `pipeline` が決める。
  作業ツリーで import 元と import 先がともに消えていても、依存先が見える状態で問い合わせる。
  TypeScript では欠落ファイルが揃う前に開いたものを順に閉じて開き直し、解決失敗のキャッシュを残さない。
  ワークスペースの根・所属の問い合わせは候補ファイルから決め、追加で開くファイルでは広げない。
- **`lsp` はオーケストレーションを持たない。** 外部プロセスとの会話と、応答を
  こちらの型へ直す変換に閉じる。複数ステージを組み合わせる手順は `pipeline` の責務
- **`config` は既定値を持たない。** 持つのは**書かれていたかどうか**と、書かれていた値だけ。
  書かれていないキーに何を当てるかは `classification` が決める（下の「判定は 1 箇所にだけ
  置く」）。両方が既定値を持つと、片方だけ直したときに**`--explain` が出す閾値と、
  判定が当てた閾値が食い違う**
- **`classification` は `config` を知らない。** 外から動かせる閾値は
  `ConfiguredThresholds` として**受け取る**。設定ファイルが無くても・読めなくても
  判定そのものは同じ形で動く（`lsp` を直接触らないのと同じ形）
- **ドメインの宣言の型と照合は `domain_declaration` に置き、`config` に置かない。**
  宣言を持つのは `semantics`（呼び出し元・呼び出し先の数え方）と `classification::signal`
  （モジュール距離）で、`config` に置くと `classification` が `config` を知ることになる。
  `domain_declaration` は `threshold` と同じく**どこからも使う値の型**で、I/O を持たない。
  **`syntax` は宣言を知らない** — 段数は宣言に関わらず測り、宣言で重ねるのは `pipeline`
- **モジュール距離に渡すパスは起点を揃える。** `compare` の入口で、比較する両方の親ディレクトリを
  OS に解決させる。ディレクトリのリンクと `..` の扱いを揃え、ファイル名自体のリンクは辿らない。
  `syntax` は I/O をせず、受け取ったパスの綴りから段数を測る。読み取り・LSP・表示に使う元のパスは
  置き換えない
- 循環依存は全面禁止

### 依存方向を検査するタイミング

[`harness/architecture`](../harness/architecture/src/lib.rs) の `LAYERS` は、`src/` 直下のモジュールごとに直接参照してよい相手を列挙する。
参照先を先に定義し、順序に反する辺がないことをテストする。新しい層を足すときも依存先をここに書く。
同じ層の内部と `#[cfg(test)]` 専用の `test_support` は対象外。CLI の入口 `main.rs` は別クレートとして扱う。

- `cargo clippy`、`cargo check`、ビルド時に [build.rs](../build.rs) が `src/` 全体を検査する。
  参照元によって禁止する相手が違うため、同じ検査をフックからも呼べる形にした。
- Claude Code は Edit / Write / MultiEdit の前に候補を、Git の pre-commit はステージされた Rust ファイルを検査する。
  `cargo run --locked -p dryguard-architecture --example check -- src/syntax.rs < src/syntax.rs` でも単独で確かめられる。
- Rust の構文木で `crate::`、根まで戻る `super::`、グループ化した import や別名を調べる。
  文字列やコメントは対象外。マクロ展開後の参照、別のモジュールによる再公開の先、ファイル配置と異なる
  `#[path]` の解決までは追わない。これらの変更ではレビューでも依存先を確認する。

## 判定は 1 箇所にだけ置く

**シグナル → ラベルの決定木は 1 箇所にだけ書く。** `syntax` や出力側に判定が漏れると、
`--explain` が出す根拠と実際の判定が食い違い、**このツールの価値（説明可能性）が壊れる**。

「ここで先に弾いておけば速い」は判定の漏れ出しなので、やらない。速度は `syntax` の
候補列挙で解決する。

**閾値の既定値も同じ 1 箇所が持つ。** 外から動かせる閾値は `ConfiguredThresholds` に
束ねてあり、**指定が無かったキーに何を当てるかを決めているのはそこだけ**。設定を読む側
（`config`）にも既定値を置くと、片方だけ直したときに**設定を書いた人と書かなかった人とで
違う決定木が走る**。

**外から動かせるものと動かせないものを、型で分ける。** `ConfiguredThresholds` は
`--threshold` / `dryguard.toml` が動かす 3 つだけを持ち、`SEPARATE_DIRECTORY_STEPS`
（ディレクトリの段数）と `SHARED_CALLEE_DOMAINS_THRESHOLD`（呼び出し先ドメインの重なり）は
持たない。**どのシグナルに何を当てるかを組むのは
`AppliedThresholds::of` の 1 箇所**で、そこだけが両者を合わせる。

**同じ 1 箇所が「取れなかったシグナルの扱い」も持つ。** シグナルから傾き
（`classification::reason::Lean`）を出すところと決定木は同じモジュールにあり、
**取れなかったシグナルはどちらへも傾けない**（表と方針は `classification` の module doc）。
欠けた数を数えて判定を弱める規則を別に足すと、**`--explain` が出す根拠を全部足しても
判定を再現できなくなる**ので、足さない。断定に要る根拠が揃わなければ `REVIEW` へ寄るのは、
弱めた結果ではなく証拠が揃わない結果。

**これは下の「既定値で埋めない」とは別の話。** 埋めないのは**シグナルの値**
（取れなかった理由を持ったまま運ぶ）で、傾きは**その値から出す答え**。取れなかった
シグナルから傾きが出ないのは、既定値で埋めたのではなく**材料が無い**から。

## 取れなかったシグナルを既定値で埋めない

LSP が起動しない・`callHierarchy` が使えない・チャンクが切り出せないは、**すべて
「取れなかった」として構造に出す**。0.0 や「中立」で埋めると、実際にその値だったのか
取れなかったのかを後段も読者も区別できない。

これは `rules/coding.md`「不正な状態を型で表現できなくする」の適用でもある
（`f64` ではなく「取れた / 取れなかった」を持つ型で受ける）。

| NG | OK |
|---|---|
| `similarity: f64` に取れなかったとき 0.0 を入れる | `Option<Similarity>` で不在を表し、`--explain` に理由を出す |

### どこまでを「取れなかった」に数えるか

**そのシグナルの答えに効く材料が欠けたときだけ「取れなかった」にする。**
効かない材料が欠けたのは、取れたのと同じ扱いでよい。

材料が 1 つ欠けるたびに「測れない」を増やすと、**判定に効かない欠けまで測れないになる**。
逆に欠けを黙って落とすと、**確かめられなかったことを確かめた答えとして出す**。
線引きが言葉になっていないと、どちらに倒すかが巡ごとに変わる。

型シグネチャがこの適用。**比較に残る綴りを、指す先まで辿れたか**で決める
（型名なら宣言まで、型名でなければ尋ねる位置を作れるか）。

| 比較に残る綴り | 判定 | なぜ |
|---|---|---|
| 辿って開けた | 落とす（差し込んだ綴りで比べる） | 答えが出ている |
| 辿ったが開けなかった | 「測れない」（理由まで出す） | 開けていれば重なったかもしれない。綴りのまま比べた結果は答えにならない |
| **そもそも尋ねていない** | **「測れない」** | **確かめていない**。綴りが一致しただけのものを「重なる」と答えることになる |
| **そもそも型名でない** | **「測れない」** | **尋ねる位置を作れない**。指す先が書かれた場所で決まるので、綴りが一致しただけのものを「重なる」と答えることになる |

比較に残らない綴りの型名は、どれであっても落とす。差し込みで消えた・正規化で落ちた名前は、
**辿れても辿れなくても同じ答えになる**。

**「尋ねていない」の中身は 4 通りあり、言い切れることが違う**
（`semantics::type_signature` の `UntracedReason`）。

| 中身 | 言い切れること | 出し方 |
|---|---|---|
| そのチャンクが**注釈を省ける位置**の注釈を省いた | **注釈が無いことを構文木から確かめてある** | 直す先を出す（注釈を書く） |
| 比較に残る綴りの型名に、辿った記録が無い | **書かれていないのか、集め損ねたのかを区別できない** | 直す先を言い切らない |
| **ソースの引数の数と綴りの引数の数が揃わない** | **どの引数が注釈を省いたのかを言えない** | 直す先を言い切らない |
| **比較に残る綴りの型名に、辿った記録が 2 つ以上当たる**（Java だけ） | **型名は書かれていて記録もあるが、その出現がどれを指すかを言えない** | 何が起きたかを出す（集め損ねたとは出さない） |

値の型の注釈を省いた関数と、**既定値を書いて引数の注釈を省いた**関数では、hover の綴りの
その位置に推論された型名が現れるが、構文木のどこにもその名前が無いので `typeDefinition` を
向ける位置を作れない（`syntax::type_reference`）。これが 1 行目。

**ただし引数でこれを出すのは、辿った記録がある綴りに限る。** 引数の型は**チャンクの外に
書かれた注釈**から来ることがある（名前付き関数式が代入先の注釈から引数の型を受け取る形）ので、
引数リストに注釈が無いことは**ソースのどこにも書かれていないことを意味しない**。
記録が 1 つも無いときは 2 行目を先に出す（`semantics::type_signature` の `single_outcome_of`）。
**値の型にこの抜け道は無い** — 外側の注釈が綴り全体を決める形は `syntax::chunk` の
`AnnotatedPositions::AllWritten` が先に畳む。

**Rust の引数のないエイリアスの右辺の型名は、宣言側ソースの位置から解決する。**
`syntax::rust_callable::RustAliasSource` が declaration site の位置と一致する宣言を読み、
右辺の型名・プリミティブ表記の問い合わせ位置を返す。`semantics::resolved_type` が
そのファイルを開かせ、hover と definition でエイリアスの連鎖も辿る。
使用側の同名の宣言記録や型変数は流用しない。直接書かれた型もエイリアスの右辺も、
具体的な型はファイルと UTF-16 の宣言位置から作る `declared type identity` で比較する。
局所名・再輸出名・パスの綴りに依存せず、型引数は正規化して保持する。
導入した綴りは使用側で再解釈せず、型変数に捕捉させない。

**プリミティブ表記も使用側・宣言側の両方で確認する。** hover が単独のプリミティブを
返せばその型を保持し、別の型を指すならその位置の definition を辿る。
ソースを読めない・問い合わせ未提供・読めない応答は既存の理由を保持する。
`typeDefinition` の空の応答だけでは、別のプリミティブへのエイリアスを除外できない。
循環は declaration site の組で検出して `CyclicAlias`、エイリアスの展開が 32 段を
超える、または展開した右辺が 64 KiB を超えると `AliasExpansionLimit` を返す
（関連型 RHS の中の投影の再帰も同じ 2 つで止める。下の「関連型 RHS の中の投影は…」）。
展開済みの連鎖や深さに依存する失敗はキャッシュしない。キャッシュするのはソースと
再帰しない終端（と、下の完全修飾形の impl 選択が使う impl 候補の構文解析・implementation の応答、
入れ子の投影の 2 段目の候補の対象型の綴り）で、
**型名解決と配列長の評価器のキャッシュは `semantics::resolved_type::RustDeclarationCache` が持ち、
`pipeline` がセッション 1 つにつき 1 つ作ってチャンクのあいだで共有する**
（下の「ファイル単位で決まる答えをチャンク単位で問い合わせない」）。型名解決の展開中の
連鎖だけはチャンクごとに持つ（配列長の連鎖は下の段落のとおり評価 1 回ごと）。

**通常の型エイリアスのジェネリック宣言の右辺・既定値は、プリミティブと束縛された型パラメータに閉じるものに限る。**
型引数は使用側で正規化してから当てはめ、入れ子と既定値（先行する型パラメータ参照を含む）を
展開する。導入した引数は再置換せず、展開後に型変数を初出順で番号付けし直す。
宣言の型パラメータと同名のプリミティブ表記は束縛された変数として扱う。
通常の型エイリアスの境界は当てはめ時の制約に加えない。
ライフタイム・const 引数付きの宣言、別の型名や定数名を含むジェネリックの右辺・既定値、
引数の個数・種類の不一致は `UnopenableAlias`。展開候補の右辺・既定値は宣言側ソースの
プリミティブ表記への hover で確認し、shadow されていたら開かない。
型引数を取らない宣言の配列長は、下の評価経路で値を確定する。未知の型構文・関連型の選択は開かない。
差し込みは `syntax::rust_callable` が型名のノードで行い、束縛された型変数には行わない。

**Rust の直接の配列長と、型引数を取らないエイリアス RHS の配列長は、宣言側で値を評価する。**
`syntax::rust_callable::RustArrayLengths` が式・置換範囲・元の UTF-16 位置を持ち、
`semantics::resolved_type::array_length` が整数と自由な usize 定数を評価する。
定数は出現位置への hover が安定してから一意な definition で辿り、宣言側の
`usize` 表記もプリミティブへの hover で確認する。使用側の同名定数は流用しない。
対応は10/16/8/2進の整数（区切りと usize suffix）、`+ - * / %`、括弧、単一式のブロック。
関数本体の式は含めない。const generics の当てはめ・関連定数・ジェネリックエイリアスの
自由定数は対応しない。演算は checked で行い、中間値も最小の usize 幅に収まる
65535 以下に限る。宣言連鎖は32段、式は32段・128ノード、評価全体は1024ステップまで。
ソースだけをキャッシュし（型名解決と同じ `RustDeclarationCache` から引く）、
評価済み連鎖と深さに依存する失敗はキャッシュしない。連鎖と評価量は評価 1 回ごとに持つ。
循環は declaration site で検出して `CyclicArrayLength`、値・式・連鎖・作業量の上限は
`ArrayLengthEvaluationLimit`、未対応構文・無効な演算・一意に選べない定数は
`UnevaluableArrayLength` として測定不能にする。LSP とソース読み込みの失敗理由は保持する。

**関数 hover の `{const}` は、型構造の対応を確認してからソースの値へ置換する。**
両側の配列長を出現番号へ置換して `RustCallable` で正規化し、全体が一致するときだけ
同じ位置の値を差し込む。個数だけの一致では引数と戻り値を取り違える。
hover に具体的な整数が残る場合は評価値との一致も確認し、未知の式は印として扱わない。
対応できなければ `UnmatchedArrayLength`、未評価の式は綴りで比較しない。

**Self を含む関連型は、直接囲む trait impl の定義か、型変数に使用側の型を当てはめるだけで
一致する impl の定義に限って展開する。**
`syntax::rust_callable::RustProjectionSource` が投影の末尾の位置と直接の impl から
一意な関連型定義を読み、`semantics::resolved_type` が definition の返した trait メンバーの
所有 trait と impl の実装 trait の宣言位置を照合する。完全修飾形は対象が Self 自体で、
trait と型引数が同じソースの束縛環境で一致するものに限る。trait impl の中の短縮形が
supertrait の関連型を指す形も、後者の選択で開く（下の「trait impl の中の短縮形…」）。
RHS の名前は定義側の位置から辿り、impl 型変数と GAT の型引数はそれぞれの束縛元を保って
正規化した後に代入する。**RHS の単独の Self は使用側の impl の対象型を代入する**
（`RustTypeResolution::Associated` の `substitutes_self`）。RHS を書いた impl の対象型は、
直接囲む impl ならそれ自身、選んだ impl なら束縛と宣言元の照合で使用側の対象型と
一致を確かめてあるので、候補側の構文から綴り直さない。そのため使用側のソースも、
Self を含む投影を歩くときに対象型の型名を尋ねる位置として集める。
条件付き・複数の定義は
`UnresolvedAssociatedType`、未対応の RHS・ライフタイム GAT・型引数の不一致は
`UnopenableAssociatedType`。具体的な型は関連型の名前や宣言元ではなく、展開した RHS で比べる。

**直接囲む impl が別 trait の impl・inherent impl なら、完全修飾形の trait の impl を選ぶ。**
`syntax::rust_callable::RustQualifiedProjection` が使用側の trait 引数と対象型を、
`RustImplCandidate` が `implementation` の返した impl を読み、`binding_with` が
**候補の型変数に使用側の型を当てはめるだけで構文が揃うか**を確かめて、
同じ位置の型名の組と、型変数ごとの束縛を返す。組は `semantics::resolved_type` が
両側のソースの位置から辿り、具体的な宣言元か確かめたプリミティブ・開いた右辺が等しいときだけ
一致にする（綴りでは比べない）。一致する候補がちょうど 1 つのときだけ、その RHS を候補側の
ソースで解決して展開する。

- **当てはめる型は、使用側の impl の型変数か具体的な型**（`syntax::rust_callable::RustCapture`）。
  具体的な型（型変数を含む部分型を含む）は、その型名を使用側の位置から辿り、使用側の impl の
  型変数を引数に取るテンプレートにして代入する。型変数の番号は hover を読む順で決まるので、
  前もって綴った文字列にはしない。境界の無い blanket impl（`impl<T> Trait for T`）は
  `T` に Self 全体を当てはめる
- **選んでよい根拠は coherence。** 当てはめで一致し境界を持たない impl があれば、他の impl は
  重ならない。だから残りの候補を数えず、読めない候補も飛ばしてよい
- **型変数だけを当てはめた候補が一致すれば、それを選ぶ。具体的な型を当てはめた候補は、
  implementation が返した impl をすべて読んで照合し終えたときだけ選ぶ**（`semantics::resolved_type`
  の `UnselectedImpls::chosen_from`）。境界の無い impl にも暗黙の `Sized` があり、unsized な型
  （`str`・スライス・unsized な構造体）には別の impl が共存できる。使用側の型変数は Sized なので、
  型変数だけの当てはめは確実に当てはまり、unsized な型の固有 impl と blanket impl が両方
  一致しても固有 impl を選べる。対象型の末尾の名前が違う impl（候補として読めない impl を含む）は
  照合し終えた側に数えるので、別名で書いた impl を取りこぼす緩みは残る
- **選ばないもの**（偽陰性側）: 境界や where 句・const 引数を持つ候補（blanket impl を含む。
  境界を満たさない型には別の impl が共存できるので coherence では 1 つに決まらず、
  trait 解決が要る）、同じ型変数が 2 回以上現れて具体的な型に当たる候補（2 つが同じ型かを
  綴りでしか比べられない）、型変数がメソッドの型変数を含む型・型変数を先頭に持つパス・
  ライフタイムに当たる候補、属性（`cfg` など）付きの候補と `default impl`、
  使用側の where 句に**左辺が型変数そのものでない述語**がある形（Self や対象型を別の綴りで
  書いた param-env の候補でありうる。rustc も param-env を優先して正規化しない）、
  使用側の対象が**境界つきの型変数そのもの**の形（`impl<T: Other> Show for T`。境界が Self への
  param-env の候補で、supertrait 経由でも投影の trait を含みうる）、
  短縮形（supertrait の関連型を指す形と入れ子の投影は、下の別の経路で選ぶ）
- **implementation の応答は trait の宣言位置ごとに 1 回だけ尋ねる**（`RustDeclarationCache`）。
  覚えるのは `Answered` だけで、読み込み前にも返る空は覚えない
- **理由**: implementation を提供しない・空は `ImplementationNotProvided` /
  `NoImplementationSite`。一致が 2 つ以上なら `UnresolvedAssociatedType`。0 件なら、照合まで
  進めたが辿れなかった候補の理由 → 候補のファイルを読めない（`UnreadableDeclaringDocument`）→
  URI を読めない（`UnreadableImplementation`）→ `UnresolvedAssociatedType` の順
  （`semantics::resolved_type` の `UnselectedImpls`）。具体的な型を当てはめた候補が照合し終える前に
  1 つ残ったときも 0 件と同じ順で決める（候補として読めない impl だけなら
  `UnresolvedAssociatedType`）。選んだ候補に当てはめる具体的な型は、
  型名を辿れなければその理由、テンプレートにできなければ `UnopenableAssociatedType`
- **`const trait` は読めない。** tree-sitter-rust が `pub const trait` を構文エラーにするので、
  std の多くの trait（`Iterator` / `Deref` など）は所有 trait を照合できず
  `UnresolvedAssociatedType` に倒れる

**trait impl の中の短縮形 `Self::Name` が、直接囲む impl に定義が無く supertrait の関連型を
指すなら、その supertrait の impl を選ぶ。** `syntax::rust_callable::RustQualifiedProjection` の
`from_shorthand` が使用側の対象型と型変数を読み（trait 引数は空）、`RustTraitDeclaration` が
trait 宣言の supertrait（境界と `where Self:` の述語）と宣言している関連型の名前を読む。
`semantics::resolved_type` の `supertrait_projection_of` が直接囲む impl の trait から
supertrait の閉包を definition で辿り、implementation を**その supertrait を書いた trait 宣言の
位置**へ尋ねて、以降は上の完全修飾形と同じ選択（`selected_impl_projection_of`）で RHS を開く。

- **definition が返した所有 trait だけでは決めない。** 閉包の中で読めた trait 宣言のうち、
  所有 trait 以外に `Name` を宣言するものが無いときだけ選ぶ（所有 trait は definition で
  確かめてあるので、宣言を読めなくても数える）。rust-analyzer は同名の関連型を持つ
  supertrait が 2 つある形（rustc は E0221）でも片方を返す
- **読めない trait 宣言（`const trait` など）は閉包から外して辿り続ける。** 外して困るのは
  同名の関連型を読み落とすことだけで、それは rustc が拒否する形に限られる。読めないことを理由に
  測れないにすると、`trait Sub: Show + Clone` のような普通の形がまとめて落ちる
- **選ばないもの**（偽陰性側）: 所有 trait を型引数付きで書いた supertrait（`trait Sub: Convert<u8>`。
  trait 引数を照合しないので、既定の型引数の impl と形が揃って取り違える）、上の完全修飾形で
  選ばない形すべて。既定の型引数を持つ supertrait を型引数なしで書いた形（`trait Sub: Show`
  と `trait Show<T = u8>`）は、型引数なしで書いた impl とだけ照合する（`impl Show<u8> for X` は
  形が揃わず選ばない）
- **閉包の答えはチャンクをまたいで共有する**（`RustDeclarationCache` の `supertrait_owners`）。
  キーは実装している trait と関連型の宣言の組で、覚えるのは選べた答えだけ
- **理由**: 所有 trait に届かなければ、辿れなかった supertrait の最初の理由、無ければ
  `UnresolvedAssociatedType`。所有 trait 以外にも宣言する trait がある・型引数付きの supertrait も
  `UnresolvedAssociatedType`。impl を選べなかったときは上の完全修飾形と同じ順
- **inherent impl・`Name` を持たない trait の impl の中の短縮形は扱わない。** rustc が
  E0223 / E0220 で拒否する形

**関連型 RHS の中の投影は、RHS を書いた impl を使用側として再帰して開く。**
`syntax::rust_callable::RustProjectionSource` / `RustQualifiedProjection` は、メソッドの
シグネチャだけでなく impl の本体に直接書かれた関連型の定義も使用位置として読む
（`member_of`）。関連型の型変数（GAT）はメソッドの型変数と同じく使用側の impl のスコープで
綴れないものとして扱い、where 句の検査も同じ規則で行う。RHS の中の投影は**書かれた綴りの
まま尋ね**（中の Self を書き換えると、尋ねた綴りと RHS の綴りが食い違う）、開いた先の Self と
captures は**外側の RHS の型パラメータとして綴る**（`Spelling` の `self_parameter` /
`alias_parameters`）。外側を使用側で当てはめると、使用側の対象型と型変数が入る。
再帰は投影を書いたファイルと位置の組で追い、同じ組へ戻れば `CyclicAlias`、エイリアスの連鎖と
合わせて 32 段を超えれば `AliasExpansionLimit`（rustc はどちらも拒否する形なので、
別の理由を立てない）。

**入れ子の投影 `<X as Trait>::Name`（`X` が Self を含む投影）は、`X` が閉じたときだけ
2 段目の impl を選ぶ。** `syntax::rust_callable::RustNestedProjection` が `X` と外側の trait を
読み、`semantics::resolved_type` の `nested_projection_of` が `X` を辿る。`X` の解決が
型変数にも Self にも依存しない綴り（`RustTypeResolution::closed_spelling`）なら、
implementation の候補のうち対象型の綴りが等しい impl（`RustImplCandidate::closed_target`）を
選ぶ。2 段目の RHS の Self には、使用側の impl の対象型ではなく `X` を当てる
（`RustTypeResolution::with_self_bound`）。

- **選んでよい根拠は重なりの禁止。** 型パラメータの無い impl は対象型と同じ型にだけ当てはまり、
  同じ型に当てはまる impl が他にあれば coherence が禁じる。だから一致した時点で決め、
  読めない候補が残っていても選び直さない（上の「型変数だけの当てはめは確実に当てはまる」とは
  別の根拠）
- **選ばないもの**（偽陰性側）: `X` が型変数・Self に依存する形（`type Item = T` /
  `type Item = Self`。RHS を書いた impl の対象型が具体的な型でも、Self は閉じない側に数える。
  1 段目で選んだ impl の型変数に使用側の具体的な型を当てはめれば閉じる形も、当てはめる前の
  右辺で判定するので閉じない側に倒れる）、
  型パラメータか trait 引数を持つ 2 段目の impl（具体化が要る）、外側の trait が型引数を持つ形、
  `X` が型引数を取る形（`<Self as T>::Wrap<u8>`）、`'static` 以外のライフタイムか関数型を含む
  対象型（綴りがライフタイムを落とすので、`fn(&u8)` と `fn(&'a u8)` が同じ綴りになる）
- **理由**: `X` を辿れなければその理由、`X` が閉じなければ `UnresolvedAssociatedType`、
  等しい impl が無ければ上の 0 件と同じ順（`UnselectedImpls::reason_with`）
- **短縮形の入れ子（`Self::Item::Out`）は扱わない。** rustc が E0223 で拒否する形

**Swift の型名は definition で辿り、`typealias` は右辺へ開く（ジェネリックな宣言は使用側の型引数を当てはめる）。** sourcekit-lsp の
typeDefinition は型名の位置に `null` を返すので、Rust と同じく definition を尋ねる（`semantics::resolved_type` の
`swift_traced_type_names_of`）。辿った型名は綴りではなく `declared type identity` で比べる
（`SwiftDeclarationCache::declared_resolution_of`）。標準ライブラリのインタフェースは従来どおりファイル名と位置で持つ。
**標準ライブラリ以外は、同じファイル名・同じ内容の生成インタフェースに限って**、パスの一時ディレクトリを外して
UTF-16 の宣言位置で比べる（#522）。sourcekit-lsp 6.4.2 は、同じ `PackagePlugin` や `Foundation` でも尋ねた
ドキュメントごとに別の生成先へ置く。比較対象は実測した `sourcekit-lsp/GeneratedInterfaces/<10 進数>/<Module>.swiftinterface`
の形で、ファイルを読めない場合・形式が違う場合・宣言の代わりに返るファイル先頭では元のパスを使う。
行が存在しない場合や UTF-16 列が行の文字の開始位置を指さない場合も、元のパスを使う。
ファイル名・本文の照合結果はパスごとにセッション内で覚え、直接参照とエイリアスの右辺で共有する。
同名のファイルは借用した本文で照合し、未登録の本文にだけ共有領域と行の索引を作る。
辿った先がエイリアスかは**使用位置への hover**
（`typealias Amount = Int` / `public typealias Cost = Double`。修飾子の後ろの語で見る）で見分け、
`syntax::swift_callable::SwiftAliasSource` が宣言側のソースの右辺を読み、右辺の型名を**宣言側の位置から**
辿って再帰的に開く。開くのは**祖先が型引数を持たない
`struct` / `class` / `enum` / `actor` かファイルの直下だけ**の宣言（許可リスト。`extension` / `protocol` /
関数の中の宣言は、右辺が型変数を指すと `Box<Int>.Item` と `Box<String>.Item` が同じ型に開く）。
**sourcekit-lsp の生成インタフェース（`GeneratedInterfaces/<ハッシュ>/Foundation.swiftinterface` など）の宣言は、
字下げの無い行の宣言だけを開く**（`SwiftAliasSource::from_generated_interface`）。生成インタフェースは本体の無い関数を
並べるので、tree-sitter-swift ではファイルの根が ERROR になり、祖先の許可リストが使えない（6.4.2 で実測）。宣言の行と、
次の字下げの無い行までの続きだけを残して読み、メンバー（字下げされる）は開かない。右辺の型名は生成インタフェースを
開かせてその位置から辿る（`SourceDocument::with_grammar`。拡張子では作らない）。**ツールチェーンの `.swiftinterface`
（`Swift.swiftmodule` の下など）は開かない** — 右辺をモジュールで修飾して書き（`Swift::Decodable`。Swift 6.4.2 で確認）、
直接書いた `Decodable` と綴りが食い違う（`resolved_type` の `swift_alias_source_of`）。
**ジェネリックな `typealias Couple<T> = (T, T)` は右辺を型パラメータの宣言の順の番号で持ち、使用側（`Couple<Int>`）で
型引数を当てはめる**（`rules/naming.md` の `generic alias`。`SwiftOpenedType`）。型パラメータは右辺の型名として辿らない。
当てはめた後、型引数を読んだときに振った型変数の番号を展開後の出現順で振り直し、右辺に現れなかった型変数は捨てる
（`Flip<T, U>` = `(U, T)` を通る形と `(U, T)` を直接書いた形を重ねる）。当てはめないもの（`UnopenableAlias`。偽陰性側）:
型引数の数の不一致・前の区切りの型引数（`Outer<Int>.Alias`）・**境界を持つ宣言（`<T: Hashable>`）に使用側の型変数を
当てる形**（Swift は境界を使用側の関数の要求として推論する。hover の綴りにその要求が出るかは未実測で、出なければ`[T]` を直接書いた
境界の無い関数と重なる）・型パラメータの関連型（`C.Element`）に具体的な型を当てる形・`T.Type` の基底に名前で書かれた型、
メタタイプ、合成型を当てる形。Swift 6.4.2 では、プロトコルの `P` と `P.Type` を `T.Type` の基底に当てると、それぞれ
`P.Protocol` と `P.Type.Protocol` になる。宣言位置だけでは `P` がプロトコルか判断できない。
`where` 節を持つ宣言は tree-sitter-swift が宣言の外に置くので読まない（コメントを飛ばした最初の兄弟が ERROR か `where` の語かで見る。
改行を挟むと `where` が名前として読まれ、直後の兄弟だけでは見落とす）。
それ以外・ツールチェーンの `.swiftinterface` の宣言・右辺を綴らない宣言（生成インタフェースの
`public typealias NSRange` / `PlaygroundQuickLook`）・右辺に `Self` や属性がある宣言は `UnopenableAlias` で「測れない」にする
（宣言の場所のまま比べると、`Amount` と `Int` が重ならないと確かめた答えになる）。**右辺を綴らない宣言のうち、
標準ライブラリの生成インタフェースの `public typealias AnyObject` だけは宣言の場所で比べる**
（`resolved_type` の `SWIFT_BUILTIN_ALIAS_NAMES`。許可リストで、漏れは「測れない」側に倒れる）。右辺は `Builtin::AnyObject`
で利用者は書けず、標準ライブラリで直接それを指す名前は `AnyObject` だけ（Swift 6.4.2 のツールチェーンの
`Swift.swiftinterface` で確認）。見分けるのは使用側の綴りではなく宣言の行で、生成インタフェースのファイルの先頭は数えない
（利用者が宣言し直した `AnyObject` は当たらない）。`NSRange` = `_NSRange`・`PlaygroundQuickLook` = `_PlaygroundQuickLook` は
右辺の型を利用者が直接書けるので、宣言の場所で比べると同じ型を重ならないと答える。
`AnyObject` と `any AnyObject` は、ほかのプロトコルの `P` と `any P` と同じく重なる（下の「Swift の `any` は…」）。
`Swift.AnyObject` は標準ライブラリの宣言へ辿れたときモジュールの区切りを落とすので、`AnyObject` と重なる。
**標準ライブラリ以外のモジュールで修飾した型名（`Foundation.Date` / `Shop.Ledger`）は、末尾がファイルの直下の型の宣言へ
辿れたときだけ前の区切りを落とす**（`syntax::swift_callable` の `qualifier_of`）。型のメンバーとして解決した名前の宣言は
型の中にあるので、直下へ辿れたなら前の区切りはモジュールに限られる。モジュール名とは照合しない（sourcekit-lsp 6.4.2 は
`Foundation.Date` の definition に再輸出元の `FoundationEssentials.swiftinterface` を返す）。
宣言の位置づけ（`SwiftDeclarationScope`）はファイル直下・入れ子・確認不能に分ける。利用者のソースは
構文木で名前と親を確認する（`type_declarations_of`）。生成インタフェースは型宣言の名前の位置を確かめ、
字下げで見分ける（`generated_declaration_scope`）。標準ライブラリも生成行で入れ子を確認するが、宣言の識別には
従来どおりファイル名と位置を使う。`associatedtype` は囲む型の区切りを残す。
壊れた木・読めないファイル・生成されたもの以外の `.swiftinterface`・宣言と照合できない位置では、
**修飾を外せるか決められないときだけ** `UnknownSwiftDeclarationScope` で「測れない」とする
（JSON の `unopened` は `unknown-swift-declaration-scope`）。`typealias` の右辺とレシーバにも適用する。
確認不能の印は型に持たせ、展開後に残る型だけを調べる。`typealias Const<X> = Int` なら
`Const<Shop.Ledger>` から `Shop.Ledger` が消えるので、宣言が直下か分からなくても `Int` と比較できる。
無修飾の名前はそのまま比べ、前の区切りに型引数があればその区切りを残す。標準ライブラリへ辿れた
`Swift.X` は直下かの確認を要しない。入れ子と確認できた `Holder.Inner` と `Inner` が重ならない偽陰性は残る。

循環は宣言の場所で
`CyclicAlias`、32 段か展開した型が 4096 ノードを超えると `AliasExpansionLimit`（ノード数の上限は使用側で型引数を
当てはめた結果にも当てる。`Couple<Couple<…>>` は段ごとに倍になる。使用位置の残りの深さを超える場合も同じ理由で返す。
循環した宣言の使用位置には sourcekit-lsp 6.4.2 が答えないので、`CyclicAlias` はサーバが答えたときの防御）。開いた答えは
`SwiftDeclarationCache` が宣言の場所ごとに、展開に使った段数と一緒に持ち、別の連鎖の途中で使うときは
今の段数との和で上限を確かめ直す（尋ねる順で答えが変わらない）。型名の使用位置への definition と hover の
答え（宣言の場所と、エイリアスか）も、同じキャッシュが**ドキュメントのパス・位置・綴りごとに**持つ
（メンバーを直接囲む型の名前は、同じ型のメソッドすべての型名に入る）。覚えるのは尋ねた問い合わせがすべて答えたときだけで（省略形の名前は hover を尋ねない）、
開く段は連鎖ごとに上の手順を通す。標準ライブラリの省略形を持つ名前
（`Void` = `()` など）は、エイリアスかを見る前に標準ライブラリの `.swiftinterface` を指すかで通す
（`is_swift_standard_library_site`）。hover の綴りに出ないレシーバと `init` の値の型は、
`syntax::chunk` が運ぶ直接囲む型の綴りで足す（`Chunk::swift_enclosing_type`）。hover は囲む
`extension` の `where` も綴らないので、型引数（`Array<Int>` / `[Int]`）と `where` 節も同じ綴りで運び、
`where` の右辺と型引数の型名は使用位置から辿る。**`where` の左辺は辿らない** — レシーバの型変数で、
sourcekit-lsp 6.4.2 の definition は宣言ではない位置（そのモジュールの生成インタフェースの先頭）を返す。

**Swift のメンバーが使う型変数は、レシーバの宣言位置で確かめる。** `extension Option` の中に
`Option<Value>` の `Value` は宣言されていない。そこで `SwiftDeclarationCache` が definition の指す
利用者のソースからスコープと一緒に型変数を取り、`SwiftSpelling` がレシーバの制約の右辺とメンバーの
シグネチャを読むときに使う。レシーバの変数は宣言順で固定し、関数の変数だけを出現順に振り直す。
型引数付きの拡張、生成インタフェース、宣言位置や型変数の一覧を確認できない場合は束縛を補わない。
ソースから集めた照会候補のうち、束縛が判明した名前は比較時の未解決の型名に数えない。

**Swift のメタタイプは基底型を持つ型構造で比べる。** `SwiftSpelling` は `X.Type` の `X` を型名として集め、その位置に
definition を向ける。ツリー上の `user_type`・`metatype`・`bracket_qualified_type` がこの形を持つ。
単独の `any P.Type` は `P.Type` と重ね、`(any P).Type` は `P.Protocol` と重ねる。
外側のメタタイプの基底に直接書いた `any` は透過的な括弧を越えて保持する。`(any P.Type).Type` は `P.Type.Protocol` と重なり、
`P.Type.Type` とは別の型になる（Swift 6.4.2 の `ObjectIdentifier` で確認）。
バッククォート付きの ``Outer.`Type` `` は型名として辿る。
エイリアスの右辺も同じ規則で読む。固定長配列の長さや値の型引数など、比較に残せない情報を含む型は測れないとする。
型を読むときは深さを 64 層までに制限し、括弧とメタタイプ・Optional の接尾辞の層を組み立てる前に確保する。
`.Protocol` は existential 型を包む可能性があるので 2 層を確保する。型エイリアスも、展開結果を組み立てる前に使用位置に残る深さに
収まるかを確認する。
Swift の definition が空の場合は `NoSwiftDefinitionSite` とし、テキストでは sourcekit-lsp の応答を説明する。
Swift の JSON では空の definition を `no-definition-site` で表す。

**Swift の `any` は、メタタイプの基底の直下にあるものだけを比較に残す。** `any X` は `X` がプロトコル（とその合成）の
ときしか書けず、そのプロトコルを `any` 無しで書いた `X` は、メタタイプの基底の直下以外では同じ existential を指す。
**外す向き**（`any P` → `P`）にすれば、`X` がプロトコルかを宣言から知らなくてよい。外すのは `SwiftCallable::from_spelling` が
**エイリアスの当てはめと囲む型の読み取りを終えた後**（`SwiftType::without_plain_any`）で、読む時点では外さない —
型引数の `any` は当てはめでメタタイプの基底になりうる（`MetatypeOf<any P>` は `(any P).Type`）。エイリアスの右辺（`SwiftOpenedType`）も
`any` を持ったままキャッシュする。`some P` は別の型なので残す。

**Java の型名は definition で辿り、宣言の場所でそのまま比べる。** jdtls 1.63.0 の typeDefinition は
結果を持たない応答を返すので definition を尋ねる（`semantics::resolved_type` の
`java_traced_type_names_of`）。Java にエイリアスは無いので開く段は無い。**JDK の `java` パッケージの型は
完全修飾名で同定する** — jdtls はソースの無い型（JDK・依存ライブラリ）の位置の definition に空を返すが（#394 で実測）、
同じ位置の hover には `java.util.List<Integer>` の形で完全修飾名を返す（#517 で実測）。**`java` パッケージに限る** —
`java` で始まるパッケージは JDK 以外のクラスローダが拒むので同じ完全修飾名は 1 つのクラスを指すが、依存ライブラリは
別々のプロジェクトが同じ完全修飾名で版の違う jar を使える（`scan` は候補ペアのファイルすべてを含む根でサーバを 1 つだけ起こすので、1 つのセッションに複数のプロジェクトが入る）。
ソースのある利用者の型が読み込みの途中で空の definition を返しても、`java` パッケージには入らない。hover を尋ねるのは definition が空だった型名だけで、
場所の返った型は名前で比べない（別々のプロジェクトの同じ完全修飾名を同じ型と答える）。読むのは
`syntax::java_qualified_name::JavaQualifiedTypeName` で、区切りが 2 つに届かない（型変数・パッケージの位置）・
型引数の括弧が末尾でちょうど閉じない・書いた名前の区切りの並びが末尾に一致しない綴りは読まない
（`Map.Entry` の `Map` の位置は `java.util.Map` を返す）。
同定した型は宣言の場所と別の集合（`TypeSignature` の `qualified_types`）に持つ。読めなければ `NoJavaDefinitionSite` で
「測れない」に倒れる（依存ライブラリの型・解決できない型名。後者の hover は空。Rust の rust-src の案内を出さないよう
`NoDefinitionSite` と分ける）。hover が作業中・未提供・読めない応答なら、それぞれ `ServerStillWorking` /
`HoverNotProvided` / `UnreadableTypeNameHover`。
**メソッドの hover は型名を単純名で綴る**（`java.sql.Date` も `Date`）ので、比較に残る型名には、
書いた綴りの区切りの並びの末尾が一致する記録を当てる（`java.util.List` / `Outer.Inner` と書いた型も
`List` / `Inner` に当たる）。違う型を指す記録が 2 つ以上（単純名の `Date` と修飾名の `java.sql.Date`）なら、
その出現がどれを指すかを言えないので「尋ねていない」（`AmbiguousSimpleName`）に倒す
（`semantics::type_signature` の `java_records_of`）。
hover は `static` を綴らないので、インスタンスメソッドのレシーバとコンストラクタの値の型は
`syntax::chunk` が運ぶ直接囲む型の名前で足す（`Chunk::java_enclosing_type`）。囲む型を名前で
言えないメンバー（匿名クラス・enum 定数の本体）は hover を送らずに `NoSignatureReader` にする。
付け替えるのはメソッド自身の `<T>` だけ（宣言の順）で、クラスの型変数は型名として辿る。

**書かれた型名がここに来ることはある。** `syntax` が集めた型名は必ず尋ねる（TypeScript は
`pipeline`、Rust は hover の後に `semantics::type_signature` が尋ねる）が、
**集める場所の一覧に漏れがあれば、書かれた型名が集まらない**（名前付き関数式が代入先の
注釈から引数の型を受け取る形。Issue #188）。一覧は TypeScript の文法が持つ形の数だけ
増え続けるので、**漏れは前提として設計する**（`rules/coding.md`「列挙で判定を組むときは、
漏れの倒れる向きを選ぶ」）。**倒れる向きは偽陰性のまま**で、漏れても綴りのまま比べには
行かない。変わるのは出方だけなので、そこを 2 行目として分けてある。

**Why not（1 語のままにする）**: 漏れたときに `--explain` が「型注釈を書くと辿れる」と出すと、
**注釈はもう書かれている**利用者に嘘の案内を出すことになる。`unopened` を理由ごとに分けて
いるのと同じ形（`rules/coding.md`「エラー型は原因ごとにバリアントを分ける」）。

**数える単位は型名 1 つではなく、綴りの中の出現 1 つ。** 1 つのシグネチャに同じ綴りが
2 回現れ、片方だけがソースに書かれていることがある（`function build(a: Amount): Amount` の
戻り値の注釈を省いた形）。辿った記録を**綴りで引く**と、書かれていないほうが書かれたほうの
記録に乗り、**別々のモジュールの `Amount` が単一化可能に出る**（偽陽性）。

**出どころを出現ごとに持てるのは、注釈を省ける位置だけ。** hover の綴りとソースの綴りは
別物なので、出現の位置どうしを突き合わせる鍵が無い。代わりに `syntax` が
**そのチャンクの宣言が、注釈を省ける位置それぞれに注釈を書いたか**を運び（`syntax::chunk` の
`AnnotatedPositions`。`rules/naming.md` の `annotatable position`）、省かれていれば
**その位置に出た型名は綴りで引かずに「尋ねていない」へ倒す**
（`semantics::type_signature` の `NormalizedSignature::spelled_positions`）。

| 注釈を省ける位置 | 綴りに残る型名 | 判定 |
|---|---|---|
| 注釈が書かれている | 綴りで引く（辿った記録があるか） | 記録どおり |
| 注釈が省かれている | 引かない | **「測れない」** |

**省ける位置は値の型 1 つではない。** 既定値つきの引数も注釈を省けるので、**引数ごとに**
持つ（Issue #200）。チャンクにつき 1 つの真偽へ畳むと、**既定値つきの引数が 1 つあるだけで、
注釈を書いてある引数と戻り値までまとめて測れない側へ落ちる**（同じ Issue の案 1。実コーパス
（rxjs 7.8.1 の `src`）で `Normalized` を 4 件失い、塞げたのは 0 件）。

**引数の対応は添字で取る。** `syntax::type_structure` の `Callable::parameter_type_names` も
ソースの引数リストも順序を持つので、**どの出現が書かれていないか**を位置で言える
（戻り値・型引数にこの鍵は無い）。**揃わなければ引数の位置すべてを省かれた扱いへ倒し**、
理由を分ける（上の表の 3 行目）。倒れる向きは偽陰性で、同じ実コーパスでは
`Normalized` が 314 件のまま変わらない。

**その位置に型名が残るかは、差し込む前の綴りで数える**（`semantics::type_signature` の
`spelled_annotatable_position_names_of`）。**差し込みも綴りで引く**ので、引数に書かれた
エイリアスの右辺が**同じ綴りの、推論された戻り値にも入る**。差し込んだ後で数えると
開かれた側が型名として残らず、**エイリアス越しに同じ偽陽性が通る**。

**外側の型が綴りを決めるのは、型を言い切る包みと代入先の注釈だけ**（`syntax::chunk` の
`TYPE_ASSERTION_KINDS`）。`as` / `<T>x` は書かれた型がそのまま hover の綴りになるが、
**`satisfies` は照らし合わせるだけで推論された型を残す**ので「書かれている」に数えない。
値を通すだけの包み（`syntax::tree` の `TRANSPARENT_EXPRESSION_KINDS`）をそのまま流用すると、
**型を言い切らない包みが混じる**。

**倒れる向きは偽陰性。** 推論された戻り値が引数と**同じ型**を指していても、指す先が同じかは
確かめられないので測れない側へ落ちる。実コーパス（rxjs 7.8.1 の `src`、尋ねた 517 チャンク）で
測ると、この形で `Normalized` を失うのは **2 件（0.4%）**（316 → 314）。

**キーワードの型と、そのシグネチャが束縛した型変数はここに数えない。** どこで書かれても
同じ型を指す / 辿る相手が居ないので、数えると**戻り値が `void` の関数と、注釈を省いた
ジェネリック関数がまとめて測れない側へ落ちる**（下の「束縛された型変数は…」と同じ理由）。

**Why not（同じ綴りが 2 回以上現れたら測れないにする）**: 出どころを持たずに済むが、
`(a: User, b: User) => User` のように**全部が同じ記号**の、注釈を書いてある普通の
シグネチャまで測れなくなる。

**Why not（hover の綴りの出現とソースの型名の位置を突き合わせる）**: **hover の綴りは
書き換えられている**（エイリアスが開かれ、接頭辞が付く）ので、綴りの中の位置どうしを
突き合わせる鍵は無い（#187 の案 2）。**引数だけは並びが鍵になる**ので、そこは上のとおり
添字で取る（#200）。

**4 行目に入るのは、型名のノードにならない綴り。** 値の名前（`typeof localValue`）・
オブジェクト型の計算されたキー（`{ [key]: string }`）・モジュールの指定子
（`import("./local").T`）・`this` 型で、どれも `syntax::type_reference` が集める対象に
ならないので上の 3 行のどれにも入らない。だが**指す先は書いた人の位置で決まる**ので、
綴りのまま比べると**別々のファイルの構造の違う値が単一化可能に出る**（偽陽性）。
見分けるのは `syntax::type_spelling` の `names_only_types`。

**そのシグネチャ自身の引数を指す `typeof x` はここに入らない。** どこに書かれていても
同じ引数を指すので、**辿る相手が居ない**（下の「束縛された型変数は…」と同じ理由）。
束縛を運ぶのは `syntax::type_structure` の `Callable::bound_value_names` で、
比較に残る形には持ち込まない（引数の名前は型を変えないので、残すと
**名前が違うだけの 2 つが別の構造になる**）。

**見るのは綴りのまま持つ部分だけ**（`syntax::type_structure` の
`Callable::names_only_types`）。分解できた部分は型が書かれる場所だけを歩いて組み立てた形で、
そこに残る綴りは型名なので、上の 3 行が答える。

**Why not（比較に残る綴り全体で見る）**: 綴り全体を 1 度読んでも同じ答えは出るが、
**分解できた部分の答えは上の 3 行が既に出している**。同じ問いに 2 つの経路で答えると、
片方だけが新しい形に追随したときに食い違う。

**Why not（型名として数えられないものを落として、綴りのまま比べる）**: `Unifiable` は
「重なることを確かめた」という答えで、**尋ねる位置を作れなかったことはそこに残らない**。
実コーパス（rxjs 7.8.1 の `src`）で測ると、比較に使えるシグネチャ 321 件のうち
5 件（1.6%）がこの行に当たり、5 件とも `typeof` の後ろの値の名前だった。

**束縛された型変数は「尋ねていない」に数えない。** `<T>(x: T) => T` の `T` は
このシグネチャの中でだけ意味を持ち、**辿る相手が居ない**。記録が無いのは当たり前なので、
数えると**ジェネリック関数がまとめて測れない側へ落ちる**
（`docs/dryguard-plan.md`「Stage 2」の「ジェネリクスは単一化を試みる」とぶつかる）。
外すのは比較に残る綴りを数える側（`syntax::type_structure` の `Callable::type_names`）で、
**外側のスコープが束縛した型変数は外さない**（TypeScript ではそのシグネチャからは辿れないので、
落とすと別のファイルの同じ綴りと重なる）。**Rust のメソッドは直接囲む impl のヘッダーも
運ぶ**ので、その型変数をメソッド自身とは別の名前空間で付け替える。個数も別々に比べ、
impl の変数とメソッドの変数が引数・戻り値で入れ替わった形を同一視しない。
**Swift** もレシーバの宣言で束縛を確認した型変数は `SwiftCallable::type_names` に含めない。

**Rust の Self は直接囲む impl の対象型へ置き換える。** `self` / `&self` / `&mut self` は
その型の値 / 参照 / 可変参照にし、`mut self` の束縛の可変性は落とす。
対象型・impl の inline / where 境界・実装トレイトは impl のスコープで読む。
メソッドの型変数が同名の型・トレイトを shadow しても、impl 側の意味を変えない。
hover が `// Bounds from impl:` 以降に足す境界はソースの impl から読み直す。
問い合わせ位置も実ソースから採り、内側の自由関数には impl の文脈を渡さない。

**Self を含む関連型は、上の展開条件に当たるものだけを開く。** 当たらないものは理由付きで
測れない。impl が無い Self は `SiteDependentSpelling` のままで、const generics を持つ
impl は読み取り不可。型エイリアスは上記の既存の展開条件を保つ。

- **どの段で止まったかでは分けない。** 段で分けると、同じ「測れない」が
  typeDefinition・ファイルの読み込み・宣言の位置の hover に散り、
  **同じ対処を要する欠けが別々のバリアントになる**
- **理由は落とさない。** 「測れない」に畳むのは判定への効き方だけで、
  **利用者が次に何をするか**（サーバを替える / ファイルを読めるようにする /
  dryguard 側の穴）は理由が持つ（`semantics::resolved_type::UnopenedReason`）

**Why not（開けなかった型名があればシグネチャごと測れないにする）**: 比較に残らない綴りの
型名でも測れないになる。関数の名前が型名と同じ綴りで型引数を取ると
（`function Amount<T>(…)`）、**比較には残らない綴りを根拠に測れないと答える**ことになる。

**Why not（開けなかった型名を落とし、綴りのまま比べる）**: `NotUnifiable` は
「重ならないことを確かめた」という答えで、**開けなかったことはそこに残らない**。
`--explain` を読んでも、確かめた結果なのか確かめられなかったのかを区別できない。

**Why not（尋ねていない型名も綴りのまま比べる）**: 同じ理由が `Unifiable` の側にも要る。
別々のファイルが同じ綴りで構造の違う型を宣言していると、**宣言の場所が付かないまま綴りが
一致して単一化可能に出る**（偽陽性）。実コーパス（rxjs 7.8.1 の `src`）で測ると、
比較に使えるシグネチャ 360 件のうち 40 件（11.1%）がこれに当たる。

**Why not（辿った記録が無い型名があればシグネチャごと測れないにする＝束縛された型変数も
数える）**: 同じ実コーパスで 142 件（39.4%）が測れない側へ落ち、**そのうち 79 件は
型変数だけが理由**だった。

**コンストラクタが囲むクラスから受け取る型名は「尋ねていない」に当たらない。** hover は
`constructor Box<T extends Shape>(value: T): Box<T>` と綴るが、そこに載る
**クラスの名前（`Box`）も、クラスが宣言した型変数の制約・既定の型（`Shape`）も、
囲むクラスの宣言に書かれている**ので、尋ねる位置はそこに作れる（`syntax::type_reference` の
`constructed_class_references_of`。**2 つとも集める** — 名前だけにすると、制約を付けた
ジェネリッククラスのコンストラクタが測れない側へ残る）。

集める相手をそこまで広げないと、**収集対象の注釈に同じクラス名が現れないコンストラクタ**が
測れない側へ落ちる（同じ実コーパスで 23 件）。しかも**コンストラクタに戻り値の注釈は
書けない**ので、`--explain` が出す直し先が存在しないものになる。

**だから値の型は「書かれている」側で数える。** 戻り値を注釈できないのは setter も同じだが、
あちらは**受け取る引数の型**が hover の綴りになるので、引数の注釈の有無で決める
（`syntax::chunk` の `value_type_annotation_of`）。戻り値の注釈が無いことだけを根拠に
倒すと、**注釈を書いてある setter とすべてのコンストラクタがまとめて測れない側へ落ちる**。

## ファイル単位で決まる答えをチャンク単位で問い合わせない

`pipeline` が `semantics` / `lsp` へ問い合わせを組み立てるとき、**答えがチャンクではなく
ファイル（またはプロジェクト）について決まる**ものは、候補チャンクごとに呼ばない。
1 ファイルから N 個のチャンクを切り出すと、同じ答えを N 回問い合わせることになる
（`asked_paths_of` の `project marker` 探索・`AskedMembership::ask` が確かめる
`project membership` がどちらもこの形だった。pr-155 指摘 8・pr-158 指摘 8。
どちらも「その族に対応する分類が語彙に無い」と書いており、pr-158 側は
pr-155 と同じ形だと自己申告している）。

**`caller domain` のようにチャンク（シンボルの位置）ごとに答えが変わりうる問い合わせは
対象外。** 同じファイルの別の関数は参照元が別なので、ファイル単位へ畳むと答えが壊れる
（`asked_scan_semantics_of` は今も `caller domain` をチャンクごとに尋ねており、
`project membership` だけをファイルごとに 1 回へ畳んでいる）。

**呼ぶ前に、その問い合わせの答えが何に対して一意かを確認する。** ファイル単位なら
ファイルへ、プロジェクト単位ならプロジェクトへキーを揃えて 1 回だけ呼び、
結果を同じキーを持つチャンクへ配る。

| NG | OK |
|---|---|
| チャンクごとに `is_file` で祖先を辿り `project marker` を探す | ファイルごとに 1 回だけ辿り、同じファイルのチャンクへ配る |
| チャンクごとに `project membership` を尋ねる | ファイルごとに 1 回だけ尋ね、同じファイルのチャンクへ配る |
| チャンクごとに Rust の型名解決・配列長の評価器が宣言側のソースを読み、同じ trait に implementation を尋ねる | `RustDeclarationCache` をセッションごとに 1 つ作り、ファイル・trait の宣言位置をキーに共有する |
| チャンクごとに短縮形の投影の supertrait の閉包を definition で辿る | 実装している trait と関連型の宣言の組をキーに、`RustDeclarationCache` で共有する |
| チャンクごとに Swift の `typealias` の右辺の型名を宣言側から辿り直す | `SwiftDeclarationCache` をセッションごとに 1 つ作り、宣言の場所をキーに開いた答えを共有する |
| チャンクごとに Swift の型名（メンバーを直接囲む型の名前を含む）の definition / hover を尋ね直す | 同じ `SwiftDeclarationCache` で、使用位置（パス・位置・綴り）をキーに答えを共有する |
| 宣言へ辿るたびに利用者のソースを構文解析し、ファイルの直下の宣言かを確かめ直す | 同じ `SwiftDeclarationCache` で、ファイルごとに 1 回だけ解析し、名前の位置からスコープと型変数を引く表をパスごとに共有する。確認できた宣言が無いファイルも空の表を持つ |

**Why**: LSP への問い合わせは同期的な往復を伴うプロセス外呼び出しで、
`project marker` 探索も印が無い木では毎回ファイルシステムの根まで辿る。
候補チャンク数はファイル数より多いのが通常なので、チャンク単位に据え置くと
候補が増えるたびに無駄な往復が線形に増える。

## Rust・Swift・Java の参照元のテスト範囲

**Swift のチャンク化（Stage 1）と参照元の判別（Stage 2）は別。** Stage 1 で別ファイルの XCTest クラスに
拡張を結びつける場合は、チャンク化に使う版の SwiftPM マニフェストから同一テストターゲットだと確認する。
宣言と配置の要約だけを先に集め、照合を待つファイルも構文木は保持しない。必要になったとき、読み込んで
保持した同じ版のソースだけを再解析する。他のファイルは読み込んだ時点でチャンク化する。

参照元のテスト範囲は、Rust は `syntax::rust_test_scope`、Swift は `syntax::swift_test_source` と
`syntax::swift_package` が取り出す。`semantics::caller_domain` は `codebase` の読み取り結果を
`syntax` に渡し、照合して残った参照をドメインへまとめる。`pipeline` は compare / scan ごとに
`ReferenceSources` を共有する。読み込みと解析は参照元ファイルごとに一度で、SwiftPM の探索結果は
ディレクトリごとに共有する。TypeScript の参照はすべて数える。

**Java は参照元の配置で決める。** `lsp::workspace` が参照元から上へ辿り、最初に
`pom.xml` / `build.gradle` / `build.gradle.kts` が見つかったディレクトリをプロジェクトの根とする。
`--staged` でもワークスペースの探索と同じく作業ツリーの印を使う。`ReferenceSources` はその根の
`src/test/java` 以下かをパスの要素で調べ、結果を参照元ディレクトリごとに共有する。
注釈のないヘルパーも除く。同じパッケージの本番コードや、テスト配置の下にある別プロジェクトの
本番コードは残す。印が見つからない場合や独自配置は数える。ビルド設定の中身は読まない。
両側の参照元を正常に分類できた場合、片側でも参照が残らなければ `no-references` とする。
両側に残ればドメインごとの件数を出し、重なりはドメインの集合で比べる。

**Swift は範囲ではなくファイルで決める。** XCTest か Testing を import するファイル（綴りの先頭の
要素で見る。テストのターゲット・テスト支援のライブラリ・SwiftPM が `.build` に生成するテスト一覧）の
参照をすべて除き、位置は照合しない。テストは `XCTestCase` を継承したクラスの `extension`
（別のファイルにも書けるので参照元ファイル単体では継承を確かめられない）とファイルの直下の型（テストが使う
コマンドの定義）からも本番のコードを参照するので、構文の範囲で囲むと本番の参照として数える。
`#if canImport(XCTest)` の中で import する本番のファイルも、この印で除く。

SwiftPM は、参照元の最寄りの `Package.swift` で `package` の初期化に直接書いた `targets:` 配列を読む。
`testTarget` の既定配置 `Tests/<name>` か、通常の文字列リテラルで書いたパッケージ内の `path:` を
使い、リテラル配列の `sources:` で絞り、`exclude:` と `resources:` のパスをソースの範囲から外す。
パッケージの根を指定した場合は、具体的な `sources:` の指定が必要になる。
バージョン別のマニフェストがあれば、全マニフェストで所属が確認できるファイルを除く。
式で組み立てた配置は import の結果に従う。後続のターゲット変更、SwiftPM の既定配置の代替ディレクトリ、
Xcode のターゲットは読み取りの範囲外。

**除外はドメイン宣言の照合より先。** テスト内にしかない参照元が曖昧な宣言に当たっても、
本番の分布には影響しない。Rust ソースの読み取り・構文解析・位置の照合、Swift ソースの
読み取りに失敗したときはその理由を運び、読めた分だけで数えない。Swift の import を読み切れなくても、
テストフレームワークの import またはテストターゲットへの所属を確認できれば除く。
Swift ソースの import 以外の構文エラーは import の判定に影響しない。
除外後に参照がなければ `NoReferences` とする。

## モジュールの公開 API

- モジュールは `mod.rs` ではなく `<名前>.rs` + 必要なら同名フォルダで構成する
- `pub` は最小限にする。**モジュール外から触る必要があるものだけ** `pub` にする
- モジュールの内部構造へ外から直接触らない（`pub(crate)` で段階を作る）

**広げすぎと狭めすぎのうち、ツールが見られる分はツールが落とす。** `Cargo.toml` の
`[lints.rust]` が `unreachable_pub`（クレートの外から届かない `pub`）と `unnameable_types`
（外から届くのに名前で呼べない型。公開した値が抱える型を再輸出し忘れた形）を `deny` にする。

**ツールが見ない分は残る。** `lib.rs` の `pub mod` / `pub use` で外へ出した項目は
「届く」ので、**クレートの外（`tests/` / `main.rs`）が使っていなくても** `unreachable_pub` は
落とさない。`pub mod` / `pub use` を足すときは、外の使い手を grep してから足す。

## lib と bin を分ける

`src/lib.rs` が本体で、`src/main.rs` は引数を受けて呼ぶだけ。

**Why**: bin だけの構成だと、テストからしか使われていない公開 API が `dead_code` になる。
`#[allow(dead_code)]` で黙らせるのは `rules/coding.md`「lint 抑制を足さない」に反するので、
構成のほうを合わせる。統合テスト（`tests/`）が書けるようになる利点もある。
