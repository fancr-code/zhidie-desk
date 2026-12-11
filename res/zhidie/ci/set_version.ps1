# Stamps the release version 1.5.<build> into the manifests, run from the repository root.
# One script for both CI jobs and for res/zhidie/sign_and_pack.ps1, so a locally packed
# installer carries exactly the version CI would have given it.
param([string]$Build = $env:ZHIDIE_BUILD)
$ErrorActionPreference = 'Stop'
if ($Build -cnotmatch '^[1-9][0-9]*$') {
    throw 'ZHIDIE_BUILD must be a positive integer'
}
$version = "1.5.$Build"

function Set-ReleaseVersion($path, $pattern, $expected = 1) {
    $file = (Resolve-Path -LiteralPath $path).Path
    $content = [IO.File]::ReadAllText($file)
    if ([regex]::Matches($content, $pattern).Count -ne $expected) {
        throw "${path}: expected $expected release version fields"
    }
    [IO.File]::WriteAllText($file, [regex]::Replace($content, $pattern, ('${1}' + $version)))
}

$cargoVersion = 'version = ")[0-9]+\.[0-9]+\.[0-9]+(?="\r?$)'
Set-ReleaseVersion 'Cargo.toml' ('(?m)^(\[package\]\r?\nname = "rustdesk"\r?\n' + $cargoVersion)
Set-ReleaseVersion 'libs/portable/Cargo.toml' ('(?m)^(\[package\]\r?\nname = "rustdesk-portable-packer"\r?\n' + $cargoVersion)
Set-ReleaseVersion 'flutter/pubspec.yaml' '(?m)^(version: )[0-9]+\.[0-9]+\.[0-9]+(?=(?:\+[0-9]+)?\r?$)'
# Both packages use the workspace lockfile when building with --locked.
Set-ReleaseVersion 'Cargo.lock' ('(?m)^(\[\[package\]\]\r?\nname = "rustdesk(?:-portable-packer)?"\r?\n' + $cargoVersion) 2
"set_version: $version"
