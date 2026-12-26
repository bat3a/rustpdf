param([Parameter(Mandatory)][string]$Serial)
$ErrorActionPreference = "Stop"
$adb = if ($env:ANDROID_HOME) { "$env:ANDROID_HOME/platform-tools/adb.exe" } else { "$env:LOCALAPPDATA/Android/Sdk/platform-tools/adb.exe" }
function Invoke-ReaderDevice { & $adb -s $Serial @args }
# Run with the 720 x 1280 emulator showing page 1, after rendering and the initial tip.
$pkg='dev.rustpdf'
Invoke-ReaderDevice shell dumpsys gfxinfo $pkg reset | Out-Null
Invoke-ReaderDevice shell "input swipe 380 930 380 320 420 && input swipe 350 900 350 310 430 && input swipe 350 880 350 295 410 && input swipe 370 860 370 255 430 && input swipe 365 950 365 380 450 && input swipe 365 910 365 320 460"
if ($LASTEXITCODE -ne 0) { throw "Swipe sequence failed" }
Start-Sleep -Seconds 2
Invoke-ReaderDevice shell dumpsys gfxinfo $pkg | Select-String 'Total frames|Janky frames:|^[0-9]+th percentile:|Number Slow|Number Missed Vsync'  | ForEach-Object Line
Invoke-ReaderDevice shell dumpsys meminfo $pkg | Select-String 'TOTAL PSS' | ForEach-Object Line
Invoke-ReaderDevice shell dumpsys meminfo dev.rustpdf:preview:dev.rustpdf.PreviewService | Select-String 'TOTAL PSS' | ForEach-Object Line
