# Fetches WPF UI's source at its pinned release, checks the archive's SHA-256, applies this
# repository's one change to it, and leaves it where Wpf.Ui.csproj compiles it from.
#
# WPF UI (MIT) is not kept in this repository. The settings app merges it
# into its executable when it is built (ILRepack), and the merge moves its resources from
# /Wpf.Ui;component/ to /<app>;component/Wpf.Ui/. WPF UI's theme manager finds its theme
# dictionary by looking for "wpf.ui;" in the dictionary's address, which the merged address no
# longer has, so light and dark would stop following Windows. The change below makes it look
# for "wpf.ui", which both addresses have. Nothing else in the library is changed.
#
# Wpf.Ui.csproj runs this before it restores, so a plain `dotnet build` of the app fetches
# what it needs. It does nothing when the patched source is already there.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File fetch-wpf-ui.ps1 [-Destination <folder>]
param(
    # Where Wpf.Ui.csproj compiles it from, unless another folder is named.
    [string]$Destination = [IO.Path]::GetFullPath("$PSScriptRoot\..\..\..\..\.scratch\settings-netfx\wpf-ui-3.0.5")
)
$ErrorActionPreference = 'Stop'

$version = '3.0.5'
$url = "https://github.com/lepoco/wpfui/archive/refs/tags/$version.zip"
$sha256 = 'fdf9c75c7fe124b6abfedd60450263bdea467aea2f99ca97061d0e6401e5e0d7'
$marker = Join-Path $Destination '.dsx-patched'

if (Test-Path -LiteralPath $marker) {
    exit 0
}

# Windows PowerShell 5.1 may still offer only TLS 1.0 and 1.1, which GitHub refuses.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$parent = Split-Path -Parent $Destination
New-Item -ItemType Directory -Force -Path $parent | Out-Null
# Work in a folder of this run's own, so two builds that start together do not meet halfway.
$work = Join-Path $parent ".wpf-ui-$version-$PID"
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Path $work | Out-Null
try {
    $archive = Join-Path $work "wpfui-$version.zip"
    Write-Host "Fetching WPF UI $version from $url"
    # .NET itself rather than cmdlets: a Windows PowerShell started from PowerShell 7 can
    # inherit a module path that hides its own Get-FileHash and Expand-Archive.
    (New-Object Net.WebClient).DownloadFile($url, $archive)
    $stream = [IO.File]::OpenRead($archive)
    try {
        $actual = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($stream) | ForEach-Object { $_.ToString("x2") })
    } finally {
        $stream.Dispose()
    }
    if ($actual -ne $sha256) {
        throw "the WPF UI $version archive has SHA-256 $actual, not the pinned $sha256"
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($archive, $work)
    $source = Join-Path $work "wpfui-$version"

    $file = Join-Path $source 'src\Wpf.Ui\Appearance\ApplicationThemeManager.cs'
    $text = [IO.File]::ReadAllText($file)
    $before = 'internal const string LibraryNamespace = "wpf.ui;";'
    $after = 'internal const string LibraryNamespace = "wpf.ui";'
    if (-not $text.Contains($before)) {
        throw "WPF UI $version no longer has the line this change replaces in $file"
    }
    [IO.File]::WriteAllText($file, $text.Replace($before, $after), (New-Object Text.UTF8Encoding $true))
    [IO.File]::WriteAllText((Join-Path $source ".dsx-patched"), "WPF UI $version, $sha256")

    if (Test-Path -LiteralPath $Destination) {
        # Another build finished first, or an earlier run stopped before marking its folder.
        if (Test-Path -LiteralPath $marker) { exit 0 }
        Remove-Item -LiteralPath $Destination -Recurse -Force
    }
    try {
        Move-Item -LiteralPath $source -Destination $Destination
    } catch {
        if (-not (Test-Path -LiteralPath $marker)) { throw }
    }
} finally {
    if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
}
