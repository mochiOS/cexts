# mochiOS CEXT SDK

x86_64 の起動時にロードする同期型トランスポートを Rust で作成できます。
CEXT のバイナリ ABI は V1 です。PlugKit v2 はユーザー空間のドライバー起動手順を指します。

## 最初のプロジェクト

Linux x86_64 用の Rust 製コマンド `cext` が同梱されています。
`check`、`index`、`package` は単体で実行できます。ビルドにはホストの C リンカー（cc）、rustup、Cargo、
`toolchain` に記載された Rust nightly と rust-src が必要です。
初回は依存クレートの取得または Cargo のキャッシュが必要です。

```sh
# 展開した SDK ディレクトリで実行
rustup toolchain install "$(cat toolchain)" --component rust-src
./cext new ../sensor
./cext test ../sensor
./cext build ../sensor ../bundles
./cext check ../bundles
```

mochiOS のソースツリーからは `bash cexts/cext export /tmp/cext-sdk` で
実行ファイル、共通 ABI、SDK クレート、サンプルをまとめて書き出せます。
ソースツリーでのビルドは .config の KERNEL_RUST_TOOLCHAIN を使います。
生成した Cargo.toml は SDK を相対パスで参照します。移動時は依存先を調整してください。
生成例は操作番号 77 でペイロードを反転し、引数を返します。
`bundles/sensor.cext/` に manifest.toml と entry.mcx ができます。
`build` は x86_64 PIE とエントリー、再配置を検査します。
`check` には配下に *.cext があるディレクトリを渡します。
起動索引と同じパッカーで依存関係と提供インターフェースの重複を確認します。

## 実装と接続

生成したプロジェクトでは `Service::handle` に処理を書きます。次の例は引数を維持し、
本文をその場で反転します。

```rust
#![cfg_attr(not(test), no_std, no_main)]

use cext::{Context, Error, Operation, Request, Response, Service};

const ECHO: Operation = Operation::new(77);

#[cext::service(id = "org.example.sensor", version = 1)]
struct Echo;

impl Service for Echo {
    fn handle(&self, _: &Context, request: Request<'_>) -> Result<Response, Error> {
        match request.operation() {
            ECHO => {
                let argument = request.argument();
                request.payload().reverse();
                Ok(Response::value(argument))
            }
            _ => Err(Error::UnsupportedOperation),
        }
    }
}
```

- `#[cext::service]` でサービス ID とパッケージ版を一度だけ宣言します。
  版は 1 以上の u16 で、ABI は V1 のままです。既定は起動必須です。
  任意なら `required = false`、状態を持たせる場合は `init = Sensor::new()` のように
  定数式を指定します。サービスは並行呼出しに対応するため `Sync` が必要です。
- `build` が ELF の `.cext.manifest` からバンドルの manifest.toml を生成します。
  プロジェクトに同名のファイルを置くと失敗します。修正後は再ビルドしてください。
- 独自の操作は `Operation::new` で定数にします。0 は接続交渉用です。
  上限は `Operation::MAX` です。実行時に数値を検証する場合は `Operation::try_from` を使います。
  ストレージには `block::READ` などの型付き定数があります。
- `payload()` は要求を消費し、最大 4096 バイトの可変スライスを渡します。
  操作と引数は先に読み取ります。借用は呼出し中だけ有効です。
- `Response::success()` は 0、`Response::value(n)` は n を応答の引数に設定します。
  エラーは SDK が V1 のステータスに変換します。`Error::OutcomeUnknown` は処理が
  完了した可能性があるため、自動で再送しないでください。
- 初期化や停止が必要な場合は `start`、`quiesce`、`stop` を実装します。
  部分的な初期化の後でも資源を回収できるようにします。動的アンロードは対象外です。

## ホストでのテスト

`cext test` は現在のディレクトリ、`cext test <project>` は指定したプロジェクトの
バイナリをホスト向けにコンパイルし、Rust のテストランナーで実行します。
`cext new` は動作するテストを 1 件生成します。mochiOS の起動は不要です。

```sh
./cext test examples/echo
./cext test examples/echo --filter lost_reply
./cext test examples/readonly
```

下の例は上記の Echo と同じソースに追加できます。引数は 1 個で、
戻り値には `()` と `Result<(), Error>` が使えます。

```rust
#[cext::test]
fn lost_reply(host: &mut cext::TestHost<Echo>) {
    let mut data = *b"mochi";
    host.inject(cext::Fault::Timeout);
    assert_eq!(host.call(ECHO, 42, &mut data), Err(Error::OutcomeUnknown));
    assert_eq!(&data, b"mochi");
}
```

既存のプロジェクトでは SDK の依存先を更新し、先頭の `#![no_std]` と `#![no_main]` を
`#![cfg_attr(not(test), no_std, no_main)]` にまとめてください。
CLI がテスト時だけ `cext/host-test` を有効にします。テスト専用の型をファイルの先頭で
インポートする場合は `#[cfg(test)] use cext::{Fault, TestHost};` と書きます。
フィルターに一致するテストがない場合や、テストが失敗した場合は終了コードが非ゼロになります。

各テストは独自のインスタンス、仮想時計、ページ、障害設定を持ちます。
最初の `call` で自動起動します。初期資源を指定する場合は先に `host.start(&grants)` を
呼びます。`host.advance(10)` で時計が 10 ミリ秒進みます。ページ固定の上限は
1 インスタンスあたり 256 ページです。デバイスアドレスは試験用の値です。
`quiesce` と `stop` は明示的に検査できます。通常はテスト終了時に SDK が処理します。
停止処理が失敗すると、以後の操作を拒否します。隔離状態は `host.is_isolated()` で確認できます。

### 障害注入

`host.inject(cext::Fault::…)` は次にその処理に到達したときだけ発動します。
同じ障害を複数回指定できます。未使用の障害が残るとテストは失敗します。

| Fault | 発生箇所 | 観測する結果 |
| --- | --- | --- |
| Publish | 初期化後の公開 | AccessDenied。停止で初期化済みの資源を回収 |
| Pin | 次の Context::pin | None |
| Transport | 要求の送信前 | Io。サービスは操作を実行しない |
| StaleGeneration | V1 の世代検査 | InvalidArgument |
| Borrow | フレームの貸出し | InvalidArgument |
| Timeout | サービスが応答した直後 | OutcomeUnknown。呼出し元の本文は更新されず、サービス内部の変更は残る |
| Release | 公開の解除 | Busy。インスタンスを隔離し再試行を拒否 |

Timeout は完了通知の消失を再現します。実時間での中断や自動再送は行いません。
[状態を持つサービスの試験](crates/cext-sdk/tests/host.rs) と
[機器識別の試験](examples/readonly/src/main.rs) も参照してください。

ホスト上では V1 のアダプター、要求フレーム、完了通知とサービス本体を通します。
テストはホスト上で通常のプロセスとして動くため、信頼できるプロジェクトで使ってください。
本番の entry.mcx のロード、署名、実 IPC、IPM の認可・失効、DMA、割込みは
別途ゲストで確認してください。CEXT のホスト試験は保護 Domain の隔離を検証しません。

## 機器の公開と互換性

通常はスロットを指定しません。名前は `org.mochios.transport.named.<id>.v1` です。
ホストはプラットフォーム用と固定指定の枠を先に確保し、起動順に空き枠を割り当てます。
番号に依存する場合は `cext new ../sensor --slot 2` または属性の `slot = 2` で固定します。
番号は 0〜63 です。起動索引全体が 64 件までで、起動媒体も 1 件を使います。
実際に接続できる台数はワーカーなどの資源にも依存します。

[echo](examples/echo/src/main.rs) と [readonly](examples/readonly/src/main.rs) は
`Service::DEVICE` に `DeviceOffer` を設定し、SDK に PlugKit の識別応答を任せています。
機器ごとに異なる非ゼロの instance を設定してください。スロット番号と接続世代は別の値です。
drivers.service はパッケージ、クラス、プロトコル、メジャー版を照合し、HELLO の確認後に
SEND を渡して同じ機器と世代の READY を待ちます。記述子だけで権限は得られません。

従来の `Transport`、`Endpoint`、`export_transport!` と外部 manifest も利用できます。
起動媒体や独自の依存インターフェースを使う場合はこちらを選んでください。
既存の V1 バイナリのエントリーは `mcx_entry_v1` です。自動割当てと 4 以上の番号を使うには
対応したカーネル、core、capability、service-manager、drivers をまとめて更新してください。
従来のホスト向けには固定の 0〜3 を使い、起動時のハンドル転送上限にも注意してください。

CEXT は特権コードとして動作します。配布には信頼できる実装を選び、必要なバンドルを起動索引の
入力先に配置して、通常のイメージ生成と署名を行います。SDK のビルドと検査で OS の起動構成は変わりません。
サンプルは試験用の署名済みイメージにだけ組み込んでください。
