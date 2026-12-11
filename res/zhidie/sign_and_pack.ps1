# Signs the files inside the Windows x64 client and packs them into the installer again, on the
# release PC. CI cannot do this: the code-signing certificate only works here, after the owner
# has logged in to SimplySign Desktop.
#
# Why the inner files need a signature: Windows names the publisher of whatever program asks
# for administrator rights. The installed <ExeName>.exe was unsigned up to build 45, so "Run as
# administrator" showed "unknown publisher" although the downloaded installer was signed.
#
# Input:  the CI artifact zhidie-windows-x64-client-unpacked of one run, unzipped, and this
#         worktree checked out clean at that run's commit.
# Output: <OutDir>\<ExeName>-1.5.<Build>-x64.exe with its inner files and itself signed, plus a
#         list of what was signed. The result is built and checked in a work folder and moved
#         into OutDir only when everything passed; nothing that already exists is overwritten.
#
#   powershell -ExecutionPolicy Bypass -File res\zhidie\sign_and_pack.ps1 -Unpacked <dir> `
#       -Build 46 -Commit <sha> -OutDir <new folder> [-CiInstaller <CI's unsigned installer>]
param(
    [Parameter(Mandatory)][string]$Unpacked,
    [Parameter(Mandatory)][string]$Build,
    [Parameter(Mandatory)][string]$Commit,
    [Parameter(Mandatory)][string]$OutDir,
    [string]$CiInstaller,
    [string]$ExeName = 'ZhidieDesk',
    [string]$Thumbprint = '13906E82E314E546F5ADD94489F07A06061177EE',
    [string]$Root = 'E:\zhidie-build',
    [int]$Jobs = 4,
    [switch]$NoSign   # rehearsal: everything except the signatures, output marked UNSIGNED
)
$ErrorActionPreference = 'Stop'
if ($Build -cnotmatch '^[1-9][0-9]*$') { throw '-Build must be the CI run number' }
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$src = "$Root\pack-src"          # snapshot of the source
$pkg = "$src\rustdesk"           # the files that go into the installer
$stage = "$Root\pack-out"        # the result waits here until it has passed every check
$logDir = "$Root\logs"
$version = "1.5.$Build"
$suffix = if ($NoSign) { '-UNSIGNED' } else { '' }
$name = "$ExeName-$version-x64$suffix"

# Program files this project's CI builds itself: these get our signature. Every other .exe/.dll
# in the package must arrive with somebody else's valid signature (wintun.dll, the display
# driver); an unsigned file that is not listed here stops the run, so a new binary gets looked at.
$ownFiles = @(
    "$ExeName.exe", 'librustdesk.dll', 'dylib_virtual_display.dll', 'flutter_windows.dll', '*_plugin.dll',
    'lan\tailscale.exe', 'lan\tailscaled.exe', 'lan\zhidie-lan.exe', 'lan\zhidie-lan-service.exe'
)

function Step($text) { Write-Host "== $text" }
function Test-Inside($path, $parent) {
    $full = [IO.Path]::GetFullPath($path).TrimEnd('\') + '\'
    $full.StartsWith([IO.Path]::GetFullPath($parent).TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
}

# --- Preconditions. ---
$head = (git -C $repo rev-parse HEAD).Trim()
if ($head -ne $Commit) { throw "Worktree is at $head, the CI run built $Commit. Check out that commit first." }
if (git -C $repo status --porcelain) { throw 'Worktree has uncommitted changes; the installer shell would differ from the commit CI built.' }
if (-not (Test-Path "$repo\libs\hbb_common\Cargo.toml")) { throw 'Submodule libs/hbb_common is not initialized (see res/zhidie/local_check.ps1).' }
foreach ($work in $src, $stage, "$Root\pack-target") {
    if (Test-Inside $OutDir $work) { throw "-OutDir may not be inside the work folder $work (it is wiped on every run)." }
}
$outFile = Join-Path $OutDir "$name.exe"
$outList = Join-Path $OutDir "$name-inner-files.txt"
foreach ($existing in $outFile, $outList) {
    if (Test-Path -LiteralPath $existing) { throw "$existing already exists. Delivered files are never overwritten: use a new folder." }
}

# The unpacked files must be this build's: same version, x64.
$innerExe = Join-Path $Unpacked "$ExeName.exe"
if (-not (Test-Path -LiteralPath $innerExe)) { throw "$Unpacked does not contain $ExeName.exe: pass the unzipped CI artifact." }
$innerVersion = (Get-Item -LiteralPath $innerExe).VersionInfo.FileVersion
if ($innerVersion -ne $version -and -not "$innerVersion".StartsWith("$version+")) {
    throw "$innerExe is version '$innerVersion', but -Build $Build means $version. Wrong artifact?"
}
$bytes = [IO.File]::ReadAllBytes($innerExe)
$pe = [BitConverter]::ToInt32($bytes, 0x3C)
if ([BitConverter]::ToUInt16($bytes, $pe + 4) -ne 0x8664) { throw "$innerExe is not an x64 program; this script packs the x64 client only." }
$bytes = $null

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

# --- 1. Snapshot of the source, as local_check.ps1 does it; the repo is never written to. ---
Step "Snapshot $repo -> $src"
robocopy $repo $src /MIR /R:2 /W:1 /XD .git .worktrees .ccodex .cloudflare target __pycache__ .pytest_cache "$repo\flutter\build" "$repo\flutter\.dart_tool" "$repo\rustdesk" `
    /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
robocopy $Unpacked $pkg /MIR /R:2 /W:1 /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null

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

# --- 3. The same preparation CI does before it packs (zhidie-build.yml, job build-windows). ---
$env:RUSTUP_HOME = 'E:\codex\tools\rustup'; $env:CARGO_HOME = 'E:\codex\tools\cargo'; $env:RUSTUP_TOOLCHAIN = '1.75'
$env:CARGO_TARGET_DIR = "$Root\pack-target"; $env:CARGO_BUILD_JOBS = $Jobs
$env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
$venv = "$Root\pack-venv"
if (-not (Test-Path "$venv\Scripts\python.exe")) {
    Step 'Create a Python environment for the packer (brotli)'
    python -m venv $venv
    if ($LASTEXITCODE) { throw 'python -m venv failed' }
    & "$venv\Scripts\python.exe" -m pip install --quiet --proxy http://127.0.0.1:10808 -r "$repo\libs\portable\requirements.txt"
    if ($LASTEXITCODE) { throw 'pip install failed' }
}
$python = "$venv\Scripts\python.exe"
$built = "$env:CARGO_TARGET_DIR\release\rustdesk-portable-packer.exe"
if (Test-Path $built) { Remove-Item -Force $built }   # a stale shell must never pass for this run's

Push-Location $src
try {
    Step 'Brand, version, manifest'
    & $python -X utf8 res\zhidie\apply_brand.py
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
        cmd /c "`"$python`" generate.py -f ../../rustdesk/ -o . -e `"../../rustdesk/$ExeName.exe`" > `"$buildLog`" 2>&1"
        if ($LASTEXITCODE) { throw "generate.py failed: $((Get-Content $buildLog -Tail 12) -join ' | ')" }
    } finally { Pop-Location }
} finally { Pop-Location }
if (-not (Test-Path $built)) { throw "The installer shell was not built: $built" }
$staged = Join-Path $stage "$name.exe"
Copy-Item -LiteralPath $built -Destination $staged

# --- 4. Checks, on the staged file. ---
Step 'Check identity'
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
