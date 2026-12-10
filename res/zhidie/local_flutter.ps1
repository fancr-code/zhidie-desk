# Local Flutter (Dart) checks and a debug desktop run on Windows, with the Flutter SDK, RustDesk engine and SDK
# patch that zhidie-build.yml uses. Official installers still come from CI only.
# Usage: powershell -ExecutionPolicy Bypass -File res\zhidie\local_flutter.ps1 [-Setup] [-Analyze] [-Test] [-Run]
#   -Setup    install Flutter into $Root\flutter-<ver> (official zip + precache + RustDesk engine + patch); idempotent,
#             also runs implicitly when the SDK is missing
#   -Analyze  pub get --enforce-lockfile, then flutter analyze on CI's zhidie list
#   -Test     CI's zhidie flutter tests (+ test/zhidie_ui_channels_test.dart)
#   -Run      cargo build (debug) of librustdesk, then `flutter run -d windows` (debug); -RunArgs passes more flags
# Works on a snapshot of the working tree in $Root\flutter-src (the repo is never written to). In that snapshot
# brand.json's app-name becomes $AppName, so the debug app keeps its own config and IPC apart from an installed
# ZhidieDesk. Rust objects go to $Root\target (shared with local_check.ps1); pub cache in $Root\flutter-pub-cache.
# The bridge is regenerated (Flutter 3.22.3, as bridge.yml) whenever flutter_ffi.rs or the pubspec changes.
# $Root\flutter-src\target is a junction to $Root\target: delete flutter-src with `cmd /c rmdir` on the junction
# first, never with a recursive PowerShell delete. Only one build in $Root at a time.
param([switch]$Setup, [switch]$Analyze, [switch]$Test, [switch]$Run, [string[]]$RunArgs = @(), [int]$Jobs = 6,
      [string]$Root = 'E:\zhidie-build', [string]$AppName = 'ZhidieDeskDev')
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
Push-Location $repo
try {
  python res/zhidie/source_boundary.py
  if ($LASTEXITCODE) { throw 'Source boundary check failed' }
} finally { Pop-Location }
$src = "$Root\flutter-src"
$flutterVersion = '3.24.5'   # = FLUTTER_VERSION in zhidie-build.yml
# SHA-256 from https://storage.googleapis.com/flutter_infra_release/releases/releases_windows.json
$flutterSha = @{ '3.24.5' = 'b8a7485acd3c6fb23a76b7ac09f89e8d93d62fbff7147c6f5f8c5686d949eeac'
                 '3.22.3' = 'fd7e3e4f4484a8608866bdb12d82051d34f525f80710e87ecae84f5104fc264d' }
$engineUrl = 'https://github.com/rustdesk/engine/releases/download/main/windows-x64-release.zip'
$engineSha = 'ec8cabf36ee4ff24c8d98de25b00e70781eb03876265aee84d0fe554a110036e'   # = zhidie-build.yml
$sdk = "$Root\flutter-$flutterVersion"

$env:RUSTUP_HOME = 'E:\codex\tools\rustup'; $env:CARGO_HOME = 'E:\codex\tools\cargo'; $env:RUSTUP_TOOLCHAIN = '1.75'
$env:VCPKG_ROOT = "$Root\vcpkg"; $env:LIBCLANG_PATH = "$Root\llvm-15.0.6\bin"; $env:CARGO_TARGET_DIR = "$Root\target"
$env:CARGO_BUILD_JOBS = $Jobs   # 16 parallel rustc on this 16 GB PC runs out of memory
$env:PUB_CACHE = "$Root\flutter-pub-cache"
$env:ANALYZER_STATE_LOCATION_OVERRIDE = "$Root\flutter-dartserver"   # analysis server cache, instead of %LOCALAPPDATA%
$env:FLUTTER_SUPPRESS_ANALYTICS = 'true'
$env:FLUTTER_ROOT = $sdk
$basePath = "$env:CARGO_HOME\bin;$Root\cargo-tools\bin;$Root\llvm-15.0.6\bin;$env:SystemRoot\system32;$env:SystemRoot;" +
            "$env:SystemRoot\System32\WindowsPowerShell\v1.0;$(Split-Path (Get-Command git).Source)"
$env:PATH = "$sdk\bin;$basePath"
$features = 'hwcodec,vram,flutter'   # = build.py --portable --flutter --hwcodec --vram --print-features

function Step($name, [scriptblock]$body) {
  $t = [Diagnostics.Stopwatch]::StartNew()
  Write-Host "== $name" -ForegroundColor Cyan
  & $body
  Write-Host ("== {0}: {1:n0}s" -f $name, $t.Elapsed.TotalSeconds) -ForegroundColor Cyan
}
function Invoke-Native($what) {   # run a native command line given as a scriptblock; throw on a non-zero exit
  & $what; if ($LASTEXITCODE) { throw "failed ($LASTEXITCODE): $what" }
}
function Get-Verified($url, $file, $sha) {   # curl.exe honours HTTPS_PROXY; keeps a verified download for reuse
  $out = "$Root\downloads\$file"
  if (-not (Test-Path $out) -or (Get-FileHash $out -Algorithm SHA256).Hash -ne $sha) {
    curl.exe -sSL --fail --retry 3 -o "$out.part" $url; if ($LASTEXITCODE) { throw "download failed: $url" }
    if ((Get-FileHash "$out.part" -Algorithm SHA256).Hash -ne $sha) { Remove-Item "$out.part"; throw "$file`: SHA-256 mismatch" }
    Move-Item -Force "$out.part" $out
  }
  $out
}

# Flutter SDK from the official zip, then what CI does to it: precache, RustDesk's release engine, dropdown patch.
function Install-Flutter($ver, [switch]$Engine) {
  $dir = "$Root\flutter-$ver"
  if (-not (Test-Path "$dir\bin\flutter.bat")) {
    $zip = Get-Verified "https://storage.googleapis.com/flutter_infra_release/releases/stable/windows/flutter_windows_$ver-stable.zip" `
                        "flutter_windows_$ver-stable.zip" $flutterSha[$ver]
    $tmp = "$dir.tmp"; Remove-Item $tmp -Recurse -Force -EA 0; New-Item -ItemType Directory $tmp | Out-Null
    Invoke-Native { & "$env:SystemRoot\system32\tar.exe" -xf $zip -C $tmp }
    Move-Item "$tmp\flutter" $dir; Remove-Item $tmp -Recurse -Force
  }
  $env:FLUTTER_ROOT = $dir
  $env:PATH = "$dir\bin;$basePath"
  Invoke-Native { flutter --version }
  Invoke-Native { flutter config --no-analytics }
  if (-not $Engine) { return }
  Invoke-Native { flutter precache --windows }
  if ((Get-Content "$dir.engine" -EA 0) -ne $engineSha) {
    $zip = Get-Verified $engineUrl 'rustdesk-engine-windows-x64-release.zip' $engineSha
    $tmp = "$Root\downloads\rustdesk-engine"; Remove-Item $tmp -Recurse -Force -EA 0; New-Item -ItemType Directory $tmp | Out-Null
    Invoke-Native { & "$env:SystemRoot\system32\tar.exe" -xf $zip -C $tmp }
    Copy-Item "$tmp\*" "$dir\bin\cache\artifacts\engine\windows-x64-release\" -Recurse -Force
    Remove-Item $tmp -Recurse -Force
    Set-Content "$dir.engine" $engineSha   # marker outside the SDK's git checkout
  }
  $patch = "$repo\.github\patches\flutter_3.24.4_dropdown_menu_enableFilter.diff"
  cmd /c "git -C `"$dir`" apply --reverse --check `"$patch`" 2>nul"   # already applied?
  if ($LASTEXITCODE) { Invoke-Native { git -C $dir apply $patch } }
}

if ($Setup -or -not (Test-Path "$Root\flutter-$flutterVersion.engine")) {
  Step "setup Flutter $flutterVersion" { Install-Flutter $flutterVersion -Engine }
  $env:PATH = "$sdk\bin;$basePath"
}
if (-not ($Analyze -or $Test -or $Run)) { return }

# One build in $Root at a time (shared with local_check.ps1); deleted when this process exits, however it exits.
$lockPath = "$Root\build.lock"
try {
  $lock = [IO.FileStream]::new($lockPath, 'OpenOrCreate', 'ReadWrite', 'Read', 4096, 'DeleteOnClose')
} catch [IO.IOException] {
  $holder = try { $r = [IO.FileStream]::new($lockPath, 'Open', 'Read', 'ReadWrite, Delete'); try { (New-Object IO.StreamReader($r)).ReadToEnd() } finally { $r.Dispose() } } catch { '(holder unknown)' }
  throw "Another local build is using $Root; only one may run at a time. Holder: $holder"
}
$lock.SetLength(0)
$info = [Text.Encoding]::UTF8.GetBytes("pid $PID, worktree $repo, started $(Get-Date -f 'yyyy-MM-dd HH:mm:ss')")
$lock.Write($info, 0, $info.Length); $lock.Flush()
if (-not (Test-Path "$repo\libs\hbb_common\Cargo.toml")) {
  throw "Submodule libs/hbb_common is not initialized in $repo; mirroring would delete the shared copy in $src. In the worktree run: git config submodule.libs/hbb_common.url E:/claude/zhidie-desk/.git/modules/libs/hbb_common; git -c protocol.file.allow=always submodule update --init libs/hbb_common"
}

Step 'sync tree' {
  # Snapshot like local_check.ps1, but generated and tool-written files survive the mirror. /XD ephemeral is
  # essential: pub get puts symlinks into the pub cache under */flutter/ephemeral/.plugin_symlinks, and robocopy
  # purges through symlinks (even with /XJ), emptying the cached packages. Same for the target junction below.
  # Other sessions write temp files into the repo, which can vanish mid-copy: retry the mirror once.
  foreach ($try in 1..2) {
    robocopy $repo $src /MIR /XJ /R:2 /W:1 /XD .git .worktrees .ccodex .cloudflare target __pycache__ .pytest_cache platform-test-* ephemeral `
      "$repo\flutter\build" "$repo\flutter\.dart_tool" "$src\flutter\build" "$src\flutter\.dart_tool" `
      /XF bridge_generated.rs bridge_generated.io.rs version.rs generated_bridge.dart generated_bridge.freezed.dart `
          bridge_generated.h .flutter-plugins .flutter-plugins-dependencies generated_plugin_registrant.cc `
          generated_plugin_registrant.h generated_plugins.cmake "$repo\res\zhidie\brand.json" /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -lt 8) { break }
    if ($try -eq 2) { throw "robocopy failed ($LASTEXITCODE)" }
  }
  # flutter/windows/CMakeLists.txt installs ../../target/<debug|release>/librustdesk.dll
  if (-not (Test-Path "$src\target")) { New-Item -ItemType Junction "$src\target" -Target "$Root\target" | Out-Null }
  $brand = [IO.File]::ReadAllText("$repo\res\zhidie\brand.json") -replace '("app-name"\s*:\s*")[^"]*"', "`${1}$AppName`""
  if (-not (Test-Path "$src\res\zhidie\brand.json") -or [IO.File]::ReadAllText("$src\res\zhidie\brand.json") -ne $brand) {
    [IO.File]::WriteAllText("$src\res\zhidie\brand.json", $brand)
  }
  if (-not (Test-Path "$src\src\version.rs")) {   # build.rs only rewrites it when Cargo.toml changes
    $v = (Select-String -Path "$src\Cargo.toml" -Pattern '^version\s*=\s*(".*")' | Select-Object -First 1).Matches[0].Groups[1].Value
    Set-Content "$src\src\version.rs" "pub const VERSION: &str = $v;`n#[allow(dead_code)]`npub const BUILD_DATE: &str = `"$(Get-Date -f 'yyyy-MM-dd HH:mm')`";"
  }
}

# flutter_rust_bridge 1.80.1, generated exactly as bridge.yml does it: with Flutter 3.22.3, extended_text downgraded and
# flutter_3.22_bridge_pubspec.lock.diff applied, then pubspec.yaml/lock restored. (Generating with 3.24.5 resolves
# freezed 2.5.7 instead of 2.5.2 and gives a different generated_bridge.freezed.dart.) Redone when flutter_ffi.rs or
# the pubspec files change.
$bridgeKey = (@("$src\src\flutter_ffi.rs", "$src\flutter\pubspec.yaml", "$src\flutter\pubspec.lock",
                "$src\.github\patches\flutter_3.22_bridge_pubspec.lock.diff") | ForEach-Object { (Get-FileHash $_).Hash }) -join ','
$bridgeFiles = @("$src\src\bridge_generated.rs", "$src\src\bridge_generated.io.rs", "$src\flutter\lib\generated_bridge.dart",
                 "$src\flutter\lib\generated_bridge.freezed.dart")
if (($bridgeFiles | Where-Object { -not (Test-Path $_) }) -or (Get-Content "$Root\flutter-bridge.hash" -EA 0) -ne $bridgeKey) {
  Step 'bridge (Flutter 3.22.3)' {
    Install-Flutter '3.22.3'
    Push-Location $src
    try {
      $yaml = "$src\flutter\pubspec.yaml"
      [IO.File]::WriteAllText($yaml, [IO.File]::ReadAllText($yaml).Replace('extended_text: 14.0.0', 'extended_text: 13.0.0'))
      Invoke-Native { git apply .github/patches/flutter_3.22_bridge_pubspec.lock.diff }
      Push-Location flutter; try { Invoke-Native { flutter pub get --enforce-lockfile } } finally { Pop-Location }
      $t0 = Get-Date
      Invoke-Native { flutter_rust_bridge_codegen --rust-input ./src/flutter_ffi.rs --dart-output ./flutter/lib/generated_bridge.dart `
                        --c-output ./flutter/macos/Runner/bridge_generated.h --llvm-path "$Root\llvm-15.0.6" --skip-add-mod-to-lib }
      if ($bridgeFiles | Where-Object { (Get-Item $_ -EA 0).LastWriteTime -lt $t0 }) { throw 'bridge generation incomplete' }
    } finally {
      Copy-Item "$repo\flutter\pubspec.yaml", "$repo\flutter\pubspec.lock" "$src\flutter\" -Force   # keeps timestamps
      Pop-Location
      $env:FLUTTER_ROOT = $sdk
      $env:PATH = "$sdk\bin;$basePath"
    }
    Set-Content "$Root\flutter-bridge.hash" $bridgeKey
    Remove-Item "$Root\flutter-pub.hash" -EA 0   # .dart_tool now holds 3.22.3's resolution
  }
}

Push-Location "$src\flutter"
try {
  # pub get only when the pubspec changed (the later commands run with --no-pub); the bridge step resets the stamp.
  $pubKey = "$flutterVersion," + ((@("$src\flutter\pubspec.yaml", "$src\flutter\pubspec.lock") | ForEach-Object { (Get-FileHash $_).Hash }) -join ',')
  $packageConfig = "$src\flutter\.dart_tool\package_config.json"
  $sdkUri = [Uri]::new($sdk).AbsoluteUri.TrimEnd('/')
  $config = if (Test-Path $packageConfig) { Get-Content $packageConfig -Raw | ConvertFrom-Json }
  if ($config.flutterRoot -ne $sdkUri -or (Get-Content "$Root\flutter-pub.hash" -EA 0) -ne $pubKey) {
    Step "pub get (Flutter $flutterVersion)" {
      flutter pub get --offline --enforce-lockfile
      if ($LASTEXITCODE) { Invoke-Native { flutter pub get --enforce-lockfile } }
      $resolved = Get-Content $packageConfig -Raw | ConvertFrom-Json
      if ($resolved.flutterRoot -ne $sdkUri) { throw "Package resolution must use $sdkUri" }
    }
    Set-Content "$Root\flutter-pub.hash" $pubKey
  }

  $wf = Get-Content "$src\.github\workflows\zhidie-build.yml" -Raw
  if ($Analyze) {
    $m = [regex]::Match($wf, 'flutter analyze (--no-fatal-infos --no-fatal-warnings [^\r\n]+)')
    if (-not $m.Success) { throw 'analyze step not found in zhidie-build.yml' }
    Step 'analyze' { flutter analyze --no-pub ($m.Groups[1].Value -split '\s+'); if ($LASTEXITCODE) { throw 'flutter analyze found errors' } }
  }
  if ($Test) {
    $m = [regex]::Match($wf, 'run: flutter test ([^\r\n]+)')
    if (-not $m.Success) { throw 'flutter test step not found in zhidie-build.yml' }
    $tests = $m.Groups[1].Value -split '\s+'
    # A zhidie test file missing from CI's list never runs anywhere; refuse instead of passing quietly.
    $missing = @(Get-ChildItem "$src\flutter\test" -Filter 'zhidie_*_test.dart' -Name |
      ForEach-Object { "test/$_" } | Where-Object { $tests -notcontains $_ })
    if ($missing) { throw "Not in the 'Flutter tests (zhidie)' step of .github/workflows/zhidie-build.yml, so never run: $($missing -join ', '). Add them to that step's flutter test list." }
    Step 'test' { Invoke-Native { flutter test --no-pub --reporter expanded $tests } }
  }
  if ($Run) {
    Step 'cargo build (debug)' { Push-Location $src; try { Invoke-Native { cargo build --locked --lib --features $features } } finally { Pop-Location } }
    flutter run --no-pub -d windows @RunArgs
  }
} finally { Pop-Location }
