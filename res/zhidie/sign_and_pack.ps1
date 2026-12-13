# Signs the files inside the x64 client or ARM64 host and packs them into the installer again, on the
# release PC. CI cannot do this: the code-signing certificate only works here, after the owner
# has logged in to SimplySign Desktop.
#
# Why the inner files need a signature: Windows names the publisher of whatever program asks
# for administrator rights. The installed <ExeName>.exe was unsigned up to build 45, so "Run as
# administrator" showed "unknown publisher" although the downloaded installer was signed.
#
# Input:  the unzipped x64 client artifact or the ARM64 host installer, and a clean worktree
#         at that run's commit (-Repo defaults to the worktree containing this script).
# Output: <OutDir>\<ExeName>-1.5.<Build>-<x64|arm64-install>.exe with its files signed, plus a
#         list of what was signed. The result is built and checked in a work folder and moved
#         into OutDir only when everything passed; nothing that already exists is overwritten.
#
#   powershell -ExecutionPolicy Bypass -File res\zhidie\sign_and_pack.ps1 -Unpacked <dir> `
#       -Build 46 -Commit <sha> -OutDir <new folder> [-CiInstaller <CI's unsigned installer>]
#   powershell -ExecutionPolicy Bypass -File res\zhidie\sign_and_pack.ps1 -Host -CiInstaller <exe> `
#       -Build 47 -Commit <sha> -Repo <clean worktree> -OutDir <new folder> -NoSign
[CmdletBinding(DefaultParameterSetName = 'Client')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Client')][string]$Unpacked,
    [Parameter(Mandatory)][string]$Build,
    [Parameter(Mandatory)][string]$Commit,
    [Parameter(Mandatory)][string]$OutDir,
    [Parameter(Mandatory, ParameterSetName = 'Host')]
    [Parameter(ParameterSetName = 'Client')][string]$CiInstaller,
    [Parameter(ParameterSetName = 'Client')][string]$ExeName = 'ZhidieDesk',
    [string]$Thumbprint = '13906E82E314E546F5ADD94489F07A06061177EE',
    [string]$Root = 'E:\zhidie-build',
    [int]$Jobs = 4,
    [switch]$NoSign,   # rehearsal: everything except the signatures, output marked UNSIGNED
    [Parameter(Mandatory, ParameterSetName = 'Host')][Alias('Host')][switch]$HostMode,
    [string]$Repo
)
$ErrorActionPreference = 'Stop'
if ($Build -cnotmatch '^[1-9][0-9]*$') { throw '-Build must be the CI run number' }
if (-not $Repo) { $Repo = "$PSScriptRoot\..\.." }
$Repo = (Resolve-Path -LiteralPath $Repo).Path
if ($HostMode) {
    $ExeName = 'ZhidieHost'
    if (-not $PSBoundParameters.ContainsKey('Root')) { $Root = 'E:\zhidie-sign-host' }
    $Root = [IO.Path]::GetFullPath($Root).TrimEnd('\')
    $CiInstaller = (Get-Item -LiteralPath $CiInstaller).FullName
}
$src = "$Root\pack-src"          # snapshot of the source
$pkg = "$src\rustdesk"           # the files that go into the installer
$stage = "$Root\pack-out"        # the result waits here until it has passed every check
$logDir = "$Root\logs"
$version = "1.5.$Build"
$suffix = if ($NoSign) { '-UNSIGNED' } else { '' }
$name = if ($HostMode) { "$ExeName-$version-arm64-install$suffix" } else { "$ExeName-$version-x64$suffix" }

# Program files this project's CI builds itself: these get our signature. Every other .exe/.dll
# in the package must arrive with somebody else's valid signature (wintun.dll, the display
# driver); an unsigned file that is not listed here stops the run, so a new binary gets looked at.
$ownFiles = @(
    "$ExeName.exe", 'librustdesk.dll', 'dylib_virtual_display.dll', 'flutter_windows.dll', '*_plugin.dll',
    'lan\tailscale.exe', 'lan\tailscaled.exe', 'lan\zhidie-lan.exe', 'lan\zhidie-lan-service.exe'
)
if ($HostMode) {
    # build-windows-arm64, b47. lan\wintun.dll is signed by WireGuard.
    $ownFiles = @(
        'ZhidieHost.exe', 'librustdesk.dll', 'dylib_virtual_display.dll', 'flutter_windows.dll',
        'desktop_drop_plugin.dll', 'desktop_multi_window_plugin.dll', 'file_selector_windows_plugin.dll',
        'flutter_custom_cursor_plugin.dll', 'flutter_gpu_texture_renderer_plugin.dll',
        'screen_retriever_plugin.dll', 'texture_rgba_renderer_plugin.dll', 'uni_links_desktop_plugin.dll',
        'url_launcher_windows_plugin.dll', 'window_manager_plugin.dll', 'window_size_plugin.dll',
        'lan\zhidie-lan.exe', 'lan\zhidie-lan-service.exe'
    )
}

function Step($text) { Write-Host "== $text" }
function Test-Inside($path, $parent) {
    $full = [IO.Path]::GetFullPath($path).TrimEnd('\') + '\'
    $full.StartsWith([IO.Path]::GetFullPath($parent).TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
}

# --- Preconditions. ---
$head = git -C $Repo rev-parse --verify HEAD
if ($LASTEXITCODE -or $Commit -notmatch '^[0-9a-f]{7,40}$') { throw 'Expected a worktree and a CI commit SHA.' }
$expected = git -C $Repo rev-parse --verify "$Commit^{commit}"
if ($LASTEXITCODE -or $head -ne $expected -or -not $head.StartsWith($Commit, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Worktree is at $head, the CI run built $Commit. Check out that commit first."
}
$changes = git -C $Repo status --porcelain
if ($LASTEXITCODE -or $changes) { throw 'Cannot confirm a clean worktree at the commit CI built.' }
if (-not (Test-Path "$repo\libs\hbb_common\Cargo.toml")) { throw 'Submodule libs/hbb_common is not initialized (see res/zhidie/local_check.ps1).' }
foreach ($work in $src, $stage, "$Root\pack-target") {
    if (Test-Inside $OutDir $work) { throw "-OutDir may not be inside the work folder $work (it is wiped on every run)." }
    if ($HostMode -and (Test-Inside $CiInstaller $work)) { throw "-CiInstaller may not be inside $work." }
    if (Test-Inside $Repo $work) { throw "-Repo may not be inside $work." }
}
$outFile = Join-Path $OutDir "$name.exe"
$outList = Join-Path $OutDir "$name-inner-files.txt"
foreach ($existing in $outFile, $outList) {
    if (Test-Path -LiteralPath $existing) { throw "$existing already exists. Delivered files are never overwritten: use a new folder." }
}

function Assert-Arm64($path) {
    $bytes = [IO.File]::ReadAllBytes($path)
    if ($bytes.Length -lt 64 -or [BitConverter]::ToUInt16($bytes, 0) -ne 0x5A4D) { throw "Invalid executable: $path" }
    $pe = [BitConverter]::ToUInt32($bytes, 0x3C)
    if ($pe -lt 64 -or $pe -gt $bytes.Length - 24 -or [BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550 -or
        [BitConverter]::ToUInt16($bytes, $pe + 4) -ne 0xAA64) { throw "$path is not an ARM64 program." }
}

function Assert-InnerExe {
    $innerExe = Join-Path $Unpacked "$ExeName.exe"
    if (-not (Test-Path -LiteralPath $innerExe)) { throw "$Unpacked does not contain $ExeName.exe: pass the unzipped CI artifact." }
    $innerVersion = (Get-Item -LiteralPath $innerExe).VersionInfo.FileVersion
    if ($innerVersion -ne $version -and -not "$innerVersion".StartsWith("$version+")) {
        throw "$innerExe is version '$innerVersion', but -Build $Build means $version. Wrong artifact?"
    }
    if ($HostMode) { Assert-Arm64 $innerExe; return }
    $bytes = [IO.File]::ReadAllBytes($innerExe)
    $pe = [BitConverter]::ToInt32($bytes, 0x3C)
    if ([BitConverter]::ToUInt16($bytes, $pe + 4) -ne 0x8664) { throw "$innerExe is not an x64 program; this script packs the x64 client only." }
}
if (-not $HostMode) { Assert-InnerExe }

$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1 -ExpandProperty FullName
if (-not $signtool) { throw 'signtool.exe not found under Windows Kits.' }

# One run at a time: the work folders are shared. The lock disappears with this process.
New-Item -ItemType Directory -Force $logDir | Out-Null
try { $lock = [IO.FileStream]::new("$Root\pack.lock", 'OpenOrCreate', 'ReadWrite', 'None', 4096, 'DeleteOnClose') }
catch [IO.IOException] { throw "Another sign_and_pack run is using $Root." }

# signtool hangs on a login window when SimplySign Desktop is logged out, so it runs under a timeout.
function Invoke-Sign([string[]]$files) {
    if ($NoSign -or -not $files) { return }
    $out = "$logDir\signtool-out.log"; $err = "$logDir\signtool-err.log"
    $arguments = @('sign', '/fd', 'sha256', '/td', 'sha256', '/tr', 'http://time.certum.pl', '/sha1', $Thumbprint) + ($files | ForEach-Object { "`"$_`"" })
    $p = Start-Process -FilePath $signtool -ArgumentList $arguments -NoNewWindow -PassThru -RedirectStandardOutput $out -RedirectStandardError $err
    if (-not $p.WaitForExit(240000)) {
        try { $p.Kill() } catch {}
        throw 'signtool did not finish in 4 minutes. Is SimplySign Desktop logged in? Nothing was delivered.'
    }
    if ($p.ExitCode) { throw "signtool failed ($($p.ExitCode)): $((Get-Content $out, $err -Tail 6) -join ' | ')" }
}
function Test-SignedByUs($path) {
    $sig = Get-AuthenticodeSignature -LiteralPath $path
    $sig.Status -eq 'Valid' -and $sig.SignerCertificate.Thumbprint -eq $Thumbprint
}

$venv = "$Root\pack-venv"
$python = "$venv\Scripts\python.exe"
function Initialize-PackVenv {
    if (Test-Path $python) { return }
    Step 'Create a Python environment for the packer (brotli)'
    python -m venv $venv
    if ($LASTEXITCODE) { throw 'python -m venv failed' }
    & $python -m pip install --quiet --proxy http://127.0.0.1:10808 -r "$Repo\libs\portable\requirements.txt"
    if ($LASTEXITCODE) { throw 'pip install failed' }
}

function Expand-HostInstaller($installer, $destination) {
    & $python -X utf8 "$PSScriptRoot\unpack_installer.py" $installer $destination
    if ($LASTEXITCODE) { throw "Extraction failed: $installer" }
    Get-Content -Raw -Encoding UTF8 -LiteralPath "$destination\manifest.json" | ConvertFrom-Json
}

# --- 1. Snapshot of the source, as local_check.ps1 does it; the repo is never written to. ---
Step "Snapshot $repo -> $src"
robocopy $repo $src /MIR /R:2 /W:1 /XD .git .worktrees .ccodex .cloudflare target __pycache__ .pytest_cache "$repo\flutter\build" "$repo\flutter\.dart_tool" "$repo\rustdesk" `
    /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
if (-not $HostMode) {
    robocopy $Unpacked $pkg /MIR /R:2 /W:1 /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
}
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
if ($HostMode) {
    Initialize-PackVenv
    Step 'Extract ARM64 CI installer'
    $original = Expand-HostInstaller $CiInstaller "$stage\ci"
    if (-not [string]::Equals($original.main_exe, "$ExeName.exe")) { throw "Unexpected CI executable: $($original.main_exe)" }
    $Unpacked = "$stage\ci\files"
    Assert-InnerExe
    robocopy $Unpacked $pkg /MIR /IS /IT /R:2 /W:1 /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
}

# --- 2. Sign the files our CI builds; everything else must already be validly signed. ---
$toSign = @(); $rows = @()
foreach ($file in Get-ChildItem $pkg -Recurse -File | Where-Object { $_.Extension -in '.exe', '.dll' }) {
    $relative = $file.FullName.Substring($pkg.Length + 1)
    $own = [bool]($ownFiles | Where-Object { $relative -like $_ })
    $sig = Get-AuthenticodeSignature -LiteralPath $file.FullName
    if ($own) {
        if ($sig.Status -eq 'NotSigned') { $toSign += $file.FullName }
        elseif (-not (Test-SignedByUs $file.FullName)) { throw "${relative}: expected unsigned or signed by us, found $($sig.Status) by '$($sig.SignerCertificate.Subject)'" }
    } elseif ($sig.Status -ne 'Valid') {
        throw "${relative}: $($sig.Status), and it is not in `$ownFiles. Find out where this file comes from; add it to the list only if this project's CI builds it."
    } elseif ($sig.SignerCertificate.Thumbprint -eq $Thumbprint) {
        throw "${relative}: carries our signature but is not in `$ownFiles."
    }
    $rows += [pscustomobject]@{ Relative = $relative; Path = $file.FullName; Own = $own }
}
if ($rows.Relative -notcontains "$ExeName.exe") { throw "$ExeName.exe was not classified: nothing to sign." }
Step "Sign $($toSign.Count) program files of ours; $(@($rows | Where-Object { -not $_.Own }).Count) carry another publisher's valid signature and stay as they are"
for ($i = 0; $i -lt $toSign.Count; $i += 8) {
    Invoke-Sign $toSign[$i..([Math]::Min($i + 7, $toSign.Count - 1))]
}
$report = foreach ($row in $rows) {
    $sig = Get-AuthenticodeSignature -LiteralPath $row.Path
    if ($row.Own -and -not $NoSign -and -not (Test-SignedByUs $row.Path)) { throw "$($row.Relative): not signed by us after signing ($($sig.Status))" }
    "{0}`t{1}`t{2}" -f $(if ($row.Own) { 'ours' } else { 'other-publisher' }), $sig.Status, $row.Relative
}

# --- 3. Match zhidie-build.yml (build-windows or build-windows-arm64). ---
$env:RUSTUP_HOME = 'E:\codex\tools\rustup'; $env:CARGO_HOME = 'E:\codex\tools\cargo'; $env:RUSTUP_TOOLCHAIN = '1.75'
$env:CARGO_TARGET_DIR = "$Root\pack-target"; $env:CARGO_BUILD_JOBS = $Jobs
$env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
if (-not $HostMode) { Initialize-PackVenv }
$built = "$env:CARGO_TARGET_DIR\release\rustdesk-portable-packer.exe"
$brandArgs = @()
$targetArgs = ''
if ($HostMode) {
    $brandArgs = @('--host')
    $target = 'aarch64-pc-windows-msvc'
    $targetArgs = " -t $target"
    $built = "$env:CARGO_TARGET_DIR\$target\release\rustdesk-portable-packer.exe"
}
if (Test-Path $built) { Remove-Item -Force $built }   # a stale shell must never pass for this run's

Push-Location $src
try {
    Step 'Brand, version, manifest'
    & $python -X utf8 res\zhidie\apply_brand.py @brandArgs
    if ($LASTEXITCODE) { throw 'apply_brand failed' }
    & "$src\res\zhidie\ci\set_version.ps1" -Build $Build
    $manifest = "$src\res\manifest.xml"
    [string[]]$lines = [IO.File]::ReadAllLines($manifest) | Where-Object { $_ -notmatch 'dpiAware' }
    [IO.File]::WriteAllLines($manifest, $lines)
    & $python -X utf8 res\zhidie\source_boundary.py --package-dir rustdesk
    if ($LASTEXITCODE) { throw 'source_boundary --package-dir failed' }

    Step 'Pack (compress the files, build the installer shell)'
    Push-Location "$src\libs\portable"
    try {
        $buildLog = "$logDir\pack-build.log"
        cmd /c "`"$python`" generate.py -f ../../rustdesk/ -o . -e `"../../rustdesk/$ExeName.exe`"$targetArgs > `"$buildLog`" 2>&1"
        if ($LASTEXITCODE) { throw "generate.py failed: $((Get-Content $buildLog -Tail 12) -join ' | ')" }
    } finally { Pop-Location }
} finally { Pop-Location }
if (-not (Test-Path $built)) { throw "The installer shell was not built: $built" }
$staged = Join-Path $stage "$name.exe"
Copy-Item -LiteralPath $built -Destination $staged

# --- 4. Checks, on the staged file. ---
Step 'Check identity'
if ($HostMode) { Assert-Arm64 $staged }
& "$repo\res\zhidie\ci\check_identity.ps1" -Installer $staged -App "$pkg\$ExeName.exe" -Library "$pkg\librustdesk.dll"
$mine = (Get-Item -LiteralPath $staged).VersionInfo
if ($mine.FileVersion -ne $version) { throw "The installer shell is version '$($mine.FileVersion)', expected $version" }
if ($CiInstaller) {
    $ci = (Get-Item -LiteralPath $CiInstaller).VersionInfo
    foreach ($field in 'CompanyName', 'ProductName', 'FileDescription', 'OriginalFilename', 'LegalCopyright', 'FileVersion', 'ProductVersion') {
        if ($ci.$field -ne $mine.$field) { throw "$field differs from the CI build: '$($mine.$field)' here, '$($ci.$field)' in CI" }
    }
    $ratio = (Get-Item -LiteralPath $staged).Length / (Get-Item -LiteralPath $CiInstaller).Length
    if ($ratio -lt 0.97 -or $ratio -gt 1.06) { throw ("Size is {0:P1} of the CI build; expected about the same" -f $ratio) }
    "Same version details as the CI build; size {0:P1} of it" -f $ratio
}

if ($HostMode) {
    Step 'Compare the rebuilt ARM64 payload with CI'
    $rebuilt = Expand-HostInstaller $staged "$stage\rebuilt"
    if (-not $original.main_exe.Equals($rebuilt.main_exe) -or $original.files.Count -ne $rebuilt.files.Count -or
        -not [string]::Equals(($original.package_paths -join "`n"), ($rebuilt.package_paths -join "`n"))) {
        throw 'The main executable, file count or RDPKG paths differ from CI.'
    }
    $summary = "CI comparison: version fields match, size ratio $ratio, $($original.files.Count) files, main $($rebuilt.main_exe), RDPKG paths [$($rebuilt.package_paths -join ', ')]"
    $comparison = for ($i = 0; $i -lt $original.files.Count; $i++) {
        $before = $original.files[$i]
        $after = $rebuilt.files[$i]
        if (-not $before.path.Equals($after.path)) { throw "Path mismatch: $($before.path) vs $($after.path)" }
        $path = Join-Path $pkg $before.path
        $signed = -not $NoSign -and $toSign -contains $path
        $expectedHash = if ($signed) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash } else { $before.sha256 }
        if ($expectedHash -ne $after.sha256) { throw "SHA256 mismatch: $($after.path)" }
        "{0}`t{1}`t{2}`t{3}" -f $(if ($signed) { 'signed' } else { 'unchanged' }), $before.path, $before.sha256, $after.sha256
    }
    $report = @($report) + $summary + "result`tpath`tCI SHA256`trebuilt SHA256" + $comparison
    $summary
}

Step 'Sign the installer'
Invoke-Sign @($staged)
if (-not $NoSign) {
    & $signtool verify /pa /tw $staged | Out-Null
    if ($LASTEXITCODE) { throw 'signtool verify failed on the installer' }
    if (-not (Test-SignedByUs $staged)) { throw 'The installer is not signed by the expected certificate' }
}

# --- 5. Deliver: only now, and never over an existing file. ---
New-Item -ItemType Directory -Force $OutDir | Out-Null
$stagedList = Join-Path $stage "$name-inner-files.txt"
$report | Set-Content -LiteralPath $stagedList -Encoding UTF8
[IO.File]::Move($stagedList, $outList)   # throws when the target exists
[IO.File]::Move($staged, $outFile)
$item = Get-Item -LiteralPath $outFile
"DONE $($item.FullName)"
"size $($item.Length)  sha256 $((Get-FileHash -LiteralPath $outFile -Algorithm SHA256).Hash.ToLower())"
