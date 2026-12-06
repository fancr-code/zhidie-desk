# Renders the guide's mock screens (mocks.html) to PNG with headless Chrome at 2x, transparent background.
# Usage: powershell -ExecutionPolicy Bypass -File res\zhidie\site\mock\render.ps1 [-OnlyList topbar,lan]
# Output: res\zhidie\site\mock\out\<id>.png (git-ignored scratch); convert to ..\img\<id>.webp before publishing
# (1400 px wide, WebP q86). main.webp is cloudpc rendered with ?clean=1 (no callouts).
param([string]$OnlyList = "")
$Only = @($OnlyList -split "," | Where-Object { $_ })
$d = $PSScriptRoot; $url = 'file:///' + $d.Replace([char]92, [char]47) + '/mocks.html'
New-Item -ItemType Directory -Force "$d\out", "$env:TEMP\zhidie-mock-profile" | Out-Null
$sizes = [ordered]@{ topbar='1056,656'; control='1056,696'; clipboard='616,386'; drop='1056,656'; transfer='1096,676'; tray='526,486'
  golink='936,596'; lan='1036,676'; t3='1036,676'; cloudpc='1036,676'; main='1036,676' }
foreach ($k in $sizes.Keys) {
  if ($Only.Count -and $Only -notcontains $k) { continue }
  $q = if ($k -eq 'main') { '?m=cloudpc&clean=1' } else { "?m=$k" }
  & 'C:\Program Files\Google\Chrome\Application\chrome.exe' --headless=new --disable-gpu --hide-scrollbars `
    --user-data-dir="$env:TEMP\zhidie-mock-profile" --force-device-scale-factor=2 --default-background-color=00000000 `
    --window-size=$($sizes[$k]) --screenshot="$d\out\$k.png" "$url$q" 2>&1 | Select-String 'written' | ForEach-Object { "$k ok" }
}
