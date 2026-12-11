# Reads back the version details Windows shows for the built files and fails the build when
# they do not name the company that signs them.
#
# Why: the installers are signed by the company below. Builds 40 and 45 still introduced
# themselves as "RustDesk" by Purslane (apply_brand.py had missed libs/portable), and Microsoft
# Defender's reputation check flagged them on download. A signed file that names another maker
# looks repackaged. The RustDesk notices stay in the licence, the source and the About page.
#
# To fix a failure: make res/zhidie/apply_brand.py patch the manifest or .rc that stamps the
# file named in the message.
param(
    [Parameter(Mandatory)][string]$Installer,   # the self-extracting file customers download
    [Parameter(Mandatory)][string]$App,         # the program inside it
    [string]$Library                            # librustdesk.dll, checked only for upstream names
)
$ErrorActionPreference = 'Stop'
# Written with code points so the check does not depend on how this file's encoding is read.
$company = -join [char[]](0x676D, 0x5DDE, 0x77E5, 0x8FED, 0x667A, 0x80FD, 0x6709, 0x9650, 0x516C, 0x53F8)
$upstream = '(?i)(?<!lib)rustdesk|Purslane'
$problems = @()

function Read-Details($path) {
    $v = (Get-Item -LiteralPath $path).VersionInfo
    [ordered]@{
        CompanyName = $v.CompanyName; ProductName = $v.ProductName; FileDescription = $v.FileDescription
        OriginalFilename = $v.OriginalFilename; InternalName = $v.InternalName; LegalCopyright = $v.LegalCopyright
    }
}

foreach ($path in @($Installer, $App, $Library) | Where-Object { $_ }) {
    $name = Split-Path $path -Leaf
    $details = Read-Details $path
    "{0}: {1}" -f $name, (($details.GetEnumerator() | ForEach-Object { "$($_.Key)=[$($_.Value)]" }) -join ' ')
    foreach ($entry in $details.GetEnumerator()) {
        if ("$($entry.Value)" -match $upstream) { $problems += "${name}: $($entry.Key) still says '$($entry.Value)'" }
    }
    if ($path -ne $Library) {
        if ($details.CompanyName -ne $company) { $problems += "${name}: CompanyName is '$($details.CompanyName)', expected '$company'" }
        foreach ($key in 'ProductName', 'FileDescription', 'OriginalFilename') {
            if (-not $details[$key]) { $problems += "${name}: $key is empty" }
        }
    }
}
if ($problems) {
    throw ("Built files do not identify as ours:`n  " + ($problems -join "`n  ") +
        "`nMake res/zhidie/apply_brand.py patch the manifest or .rc that stamps that file.")
}
"check_identity: ok"
