# mochiOS CEXT SDK

Rust で mochiOS の起動時に読み込むトランスポートを作成し、Windows x64 または Linux x86_64 上でテストできます。
出力はどちらも x86_64 向けの CEXT ABI V1 です。

## Windows

Rustup（MSVC 版）と Visual Studio Build Tools の「C++ によるデスクトップ開発」（Windows SDK を含む）を用意してください。
インストーラーで CEXT SDK を選び、新しい PowerShell を開きます。ZIP を使う場合は `$sdk` に展開先を指定してください。
書き込み可能な作業フォルダーで実行します。WSL は不要です。

```powershell
$sdk = "$env:ProgramFiles\mochiOS\SDK\cext"
rustup toolchain install (Get-Content "$sdk\toolchain" -Raw).Trim() --profile minimal --component rust-src
# ZIP を使う場合だけ次の行を実行します。
# $env:Path = "$sdk;$env:Path"
cext new sensor
cext test sensor
cext build sensor bundles
cext check bundles
```

## Linux

`cc` と rustup を用意し、展開した SDK のディレクトリで実行します。

```sh
rustup toolchain install "$(cat toolchain)" --profile minimal --component rust-src
./cext new ../sensor
./cext test ../sensor
./cext build ../sensor ../bundles
./cext check ../bundles
```

初回は Cargo が依存クレートを取得します。`sensor/src/main.rs` を編集し、テストとビルドを繰り返してください。
成果物は `bundles/sensor.cext/` に出力されます。

[サービス実装・障害注入・互換性](docs/guide.md) · [サンプル](examples/) · [ライセンス](license)
