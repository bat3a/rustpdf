# Generate bundled license text from the locked dependency sources already fetched by Cargo.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$metadata = cargo metadata --manifest-path native/Cargo.toml --format-version 1 --locked --filter-platform aarch64-linux-android | ConvertFrom-Json
if ($LASTEXITCODE) { throw "Cargo metadata failed" }
$dir = "build/notices"
New-Item -ItemType Directory -Force $dir | Out-Null
$notices = [Text.StringBuilder]::new()
[void]$notices.AppendLine((Get-Content ../LICENSE -Raw))
foreach ($pkg in $metadata.packages | Sort-Object name,version) {
    if (!$pkg.source) {continue}
    [void]$notices.AppendLine("---- $($pkg.name) $($pkg.version)    $($pkg.license) ----")
    [void]$notices.AppendLine("https://crates.io/crates/$($pkg.name)/$($pkg.version)")
    $texts = Get-ChildItem -LiteralPath (Split-Path $pkg.manifest_path) -File | Where-Object Name -Match '^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT)'
    foreach ($file in $texts) { [void]$notices.AppendLine([IO.File]::ReadAllText($file.FullName)) }
    if (!$texts) {
        $sibling = $metadata.packages | Where-Object { $_.repository -eq $pkg.repository -and $_.name -in @("alloc-no-stdlib","jni-sys") } | Select-Object -Last 1
        if (!$sibling) { throw "Check notices for $($pkg.name)" }
        [void]$notices.AppendLine("See shared project license under $($sibling.name) $($sibling.version)")
    }
}
[IO.File]::WriteAllText((Join-Path $PWD "$dir/NOTICES.txt"),$notices.ToString())

