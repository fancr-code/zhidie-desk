# Local `cargo check` + zhidie unit tests for Windows, same toolchain/deps/features as zhidie-build.yml.
# Usage: powershell -ExecutionPolicy Bypass -File res\zhidie\local_check.ps1 [-NoTest] [-Release]
# Builds a snapshot of the working tree in $Root\src (the repo is never written to); output in $Root\target.
param([switch]$NoTest, [switch]$Release, [int]$Jobs = 6, [string]$Root = 'E:\zhidie-build')
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$files = Get-ChildItem -LiteralPath "$repo\src", "$repo\flutter\lib" -Recurse -File -Force
$forbiddenNames = @($files | Where-Object { $_.Name -match 'zhidie_t3|zhidie_bridge' })
$forbiddenSource = @($files | Select-String -SimpleMatch -Pattern '--zhidie-t3' -List)
if ($forbiddenNames.Count -or $forbiddenSource.Count) {
  $forbiddenNames | ForEach-Object { Write-Host $_.FullName }
  $forbiddenSource | ForEach-Object { Write-Host ("{0}:{1}" -f $_.Path, $_.LineNumber) }
  throw '智能体/本机桥代码属于闭源的知迭智能体，不能放进本仓库'
}
$src = "$Root\src"
$env:RUSTUP_HOME = 'E:\codex\tools\rustup'; $env:CARGO_HOME = 'E:\codex\tools\cargo'; $env:RUSTUP_TOOLCHAIN = '1.75'
$env:VCPKG_ROOT = "$Root\vcpkg"; $env:LIBCLANG_PATH = "$Root\llvm-15.0.6\bin"; $env:CARGO_TARGET_DIR = "$Root\target"
$env:CARGO_BUILD_JOBS = $Jobs   # 16 parallel rustc on this 16 GB PC runs out of memory building the test binary
$env:PATH = "$env:CARGO_HOME\bin;$Root\cargo-tools\bin;$Root\llvm-15.0.6\bin;$env:SystemRoot\system32;$env:SystemRoot;$env:SystemRoot\System32\WindowsPowerShell\v1.0;$(Split-Path (Get-Command git).Source)"
$features = 'hwcodec,vram,flutter'   # = build.py --portable --flutter --hwcodec --vram --print-features

# One build in $Root at a time (shared with local_flutter.ps1). The lock file is deleted when this process exits,
# however it exits; a second run fails here and names the holder.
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
# A worktree without the submodule would make the mirror below delete the shared copy of it.
if (-not (Test-Path "$repo\libs\hbb_common\Cargo.toml")) {
  throw "Submodule libs/hbb_common is not initialized in $repo; mirroring would delete the shared copy in $src. In the worktree run: git config submodule.libs/hbb_common.url E:/claude/zhidie-desk/.git/modules/libs/hbb_common; git -c protocol.file.allow=always submodule update --init libs/hbb_common"
}

# Snapshot (incremental: robocopy keeps timestamps, so cargo only rebuilds what changed). Generated files are kept
# by name: the bridge, and src/version.rs, which build.rs writes into the source tree.
robocopy $repo $src /MIR /R:2 /W:1 /XD .git .worktrees .ccodex .cloudflare target __pycache__ .pytest_cache platform-test-* "$repo\flutter\build" "$repo\flutter\.dart_tool" `
  /XF bridge_generated.rs bridge_generated.io.rs version.rs /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
if (-not (Test-Path "$src\src\version.rs")) {   # build.rs only rewrites it when Cargo.toml changes
  $v = (Select-String -Path "$src\Cargo.toml" -Pattern '^version\s*=\s*(".*")' | Select-Object -First 1).Matches[0].Groups[1].Value
  Set-Content "$src\src\version.rs" "pub const VERSION: &str = $v;`n#[allow(dead_code)]`npub const BUILD_DATE: &str = `"$(Get-Date -f 'yyyy-MM-dd HH:mm')`";"
}

# flutter_rust_bridge 1.80.1, Rust side only, regenerated when flutter_ffi.rs changes. The codegen writes
# bridge_generated*.rs and then fails in its Dart phase (no Dart SDK here); that failure is expected.
$ffiHash = (Get-FileHash "$src\src\flutter_ffi.rs").Hash
if (-not (Test-Path "$src\src\bridge_generated.rs") -or (Get-Content "$Root\bridge.hash" -EA 0) -ne $ffiHash) {
  $t0 = Get-Date
  Push-Location $src
  try { $ErrorActionPreference = 'Continue'
        flutter_rust_bridge_codegen --rust-input src/flutter_ffi.rs --dart-output "$Root\bridge\generated_bridge.dart" `
          --c-output "$Root\bridge\bridge_generated.h" --skip-deps-check --no-build-runner --skip-add-mod-to-lib 2>&1 |
          Select-String 'Phase|ERROR|panicked' | Out-Host
  } finally { Pop-Location; $ErrorActionPreference = 'Stop' }
  if ((Get-Item "$src\src\bridge_generated.rs" -EA 0).LastWriteTime -lt $t0) { throw 'bridge generation failed' }
  Set-Content "$Root\bridge.hash" $ffiHash
}

Push-Location $src
try {
  $prof = if ($Release) { @('--release') } else { @() }
  cargo check --locked --lib --features $features @prof
  if ($LASTEXITCODE) { throw 'cargo check failed' }
  if (-not $NoTest) {
    cargo test --locked --lib --features $features @prof zhidie
    if ($LASTEXITCODE) { throw 'cargo test failed' }
  }
} finally { Pop-Location }
