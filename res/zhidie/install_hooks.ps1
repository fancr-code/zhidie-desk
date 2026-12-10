$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$hook = git -C $repo rev-parse --path-format=absolute --git-path hooks/pre-push
if ($LASTEXITCODE -or -not $hook) { throw 'Cannot locate Git pre-push hook' }
$script = @'
#!/bin/sh
set -eu
cd "$(git rev-parse --show-toplevel)"
if command -v python >/dev/null 2>&1; then
    exec python res/zhidie/source_boundary.py --pre-push "$1"
fi
exec python3 res/zhidie/source_boundary.py --pre-push "$1"
'@ -replace "`r`n", "`n"
$script += "`n"
if (Test-Path -LiteralPath $hook) {
  if ([IO.File]::ReadAllText($hook) -eq $script) { return }
  throw "An existing pre-push hook is installed at $hook. Add the source boundary check there."
}
$null = New-Item -ItemType Directory -Force (Split-Path -Parent $hook)
[IO.File]::WriteAllText($hook, $script)
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
  chmod +x $hook
  if ($LASTEXITCODE) { throw "Cannot make pre-push hook executable: $hook" }
}
Write-Host "Installed pre-push hook at $hook"
