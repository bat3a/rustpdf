param([switch]$Initialize)
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$dir = "$HOME/.android/rustpdf-release"
$env:RUSTPDF_STORE = "$dir/rustpdf.p12"
try {
    if ($Initialize) {
        if (Test-Path $dir) { throw "Signing folder exists. Refusing to replace it." }
        New-Item -ItemType Directory $dir | Out-Null
        $bytes = New-Object byte[] 32
        $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
        $rng.GetBytes($bytes)
        $rng.Dispose()
        $env:RUSTPDF_PASSWORD = [Convert]::ToBase64String($bytes)
        ConvertTo-SecureString $env:RUSTPDF_PASSWORD -AsPlainText -Force | ConvertFrom-SecureString | Set-Content "$dir/password.dpapi"
        keytool -genkeypair -storetype PKCS12 -keystore $env:RUSTPDF_STORE -storepass:env RUSTPDF_PASSWORD -alias rustpdf -keyalg RSA -keysize 4096 -validity 10950 -dname "CN=RustPDF Android"
        if ($LASTEXITCODE) { throw "Key creation failed" }
        return
    }
    $secure = Get-Content "$dir/password.dpapi" | ConvertTo-SecureString
    $env:RUSTPDF_PASSWORD = [System.Net.NetworkCredential]::new("",$secure).Password
    ./gradlew.bat assembleRelease
    if ($LASTEXITCODE) { throw "Release failed" }
    New-Item -ItemType Directory -Force ../dist | Out-Null
    $apk = Get-Item "build/outputs/apk/release/RustPDF-release.apk"
    $version = [regex]::Match((Get-Content build.gradle -Raw), "versionName '([0-9.]+)'").Groups[1].Value
    if (!$version) { throw "Missing versionName" }
    Copy-Item -LiteralPath $apk.FullName -Destination "../dist/RustPDF-$version-universal.apk"
} finally {
    Remove-Item Env:RUSTPDF_PASSWORD -ErrorAction SilentlyContinue
    Remove-Item Env:RUSTPDF_STORE -ErrorAction SilentlyContinue
}


