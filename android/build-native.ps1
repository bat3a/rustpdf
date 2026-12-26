param([string[]]$Abis = @("arm64-v8a","x86_64","armeabi-v7a","x86"))
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "$env:LOCALAPPDATA/Android/Sdk" }
$bin = "$sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin"
$targets = @{"arm64-v8a"="aarch64-linux-android";"armeabi-v7a"="armv7-linux-androideabi";"x86_64"="x86_64-linux-android";"x86"="i686-linux-android"}
foreach ($abi in $Abis) {
    $target = $targets[$abi]
    if (!$target) { throw "Unsupported ABI $abi" }
    $key = $target.ToUpper().Replace("-","_")
    $triple = $target.Replace("armv7-","armv7a-")
    Set-Item "Env:CARGO_TARGET_${key}_LINKER" "$bin/clang.exe"
    Set-Item "Env:CARGO_TARGET_${key}_RUSTFLAGS" "-C link-arg=--target=${triple}26 -C link-arg=-Wl,-z,max-page-size=16384"
    cargo build --locked --manifest-path native/Cargo.toml --release --target $target -j 4
    if ($LASTEXITCODE) { throw "Native build failed for $abi" }
    $dest = "build/rustJni/$abi"
    New-Item -ItemType Directory -Force $dest | Out-Null
    Copy-Item "native/target/$target/release/librustpdf_mobile.so" $dest
}
