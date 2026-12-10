$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$hook = git -C $repo rev-parse --path-format=absolute --git-path hooks/pre-push
if ($LASTEXITCODE -or -not $hook) { throw 'Cannot locate Git pre-push hook' }
$common = git -C $repo rev-parse --path-format=absolute --git-common-dir
if ($LASTEXITCODE -or -not $common) { throw 'Cannot locate Git common directory' }
$legacy = @'
#!/bin/sh
set -eu
cd "$(git rev-parse --show-toplevel)"
if command -v python >/dev/null 2>&1; then
    exec python res/zhidie/source_boundary.py --pre-push "$1"
fi
exec python3 res/zhidie/source_boundary.py --pre-push "$1"
'@ -replace "`r`n", "`n"
$legacy += "`n"
$script = @'
#!/bin/sh
set -eu
cd "$(git rev-parse --show-toplevel)"
checker=res/zhidie/source_boundary.py
if [ ! -f "$checker" ]; then
    checker="$(git rev-parse --path-format=absolute --git-common-dir)/hooks/zhidie_source_boundary.py"
fi
if command -v python >/dev/null 2>&1; then
    exec python "$checker" --pre-push "$1"
fi
exec python3 "$checker" --pre-push "$1"
'@ -replace "`r`n", "`n"
$script += "`n"
$existing = $null
if (Test-Path -LiteralPath $hook) {
  $existing = [IO.File]::ReadAllText($hook)
  if ($existing -cne $script -and $existing -cne $legacy) {
    throw "An existing pre-push hook is installed at $hook. Add the source boundary check there."
  }
}
$sharedHooks = Join-Path $common 'hooks'
$null = New-Item -ItemType Directory -Force $sharedHooks
Copy-Item -LiteralPath "$PSScriptRoot\source_boundary.py" -Destination (Join-Path $sharedHooks 'zhidie_source_boundary.py') -Force
if ($existing -ceq $script) { return }
$null = New-Item -ItemType Directory -Force (Split-Path -Parent $hook)
[IO.File]::WriteAllText($hook, $script)
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
  chmod +x $hook
  if ($LASTEXITCODE) { throw "Cannot make pre-push hook executable: $hook" }
}
Write-Host "Installed pre-push hook at $hook"
