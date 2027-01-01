# Writes NOTICE.txt: the licences of everything that is merged into DsxSettings.exe. It fails when
# one of the packages ships none.
#
#   notice.ps1 -Output <file> -WpfUi <its source> -Packages <folder>[;<folder>...]
param(
    [Parameter(Mandatory)][string]$Output,
    [Parameter(Mandatory)][string]$WpfUi,
    [Parameter(Mandatory)][string]$Packages
)
$ErrorActionPreference = 'Stop'

# The names of what has each text, in the order they were found.
$texts = [ordered]@{}
function Read-Text($file) { [IO.File]::ReadAllText($file).Replace("`r`n", "`n").Trim() }
function Add-Text($name, $file, $text = (Read-Text $file)) {
    if (-not $texts.Contains($text)) { $texts[$text] = New-Object Collections.Generic.List[string] }
    if (-not $texts[$text].Contains($name)) { $texts[$text].Add($name) }
}

Add-Text 'WPF UI (https://github.com/lepoco/wpfui)' "$WpfUi\LICENSE"
# What WPF UI took from others. Its folder also has the licence of a font that it only names and
# that Windows itself has.
foreach ($part in 'Fluent System Icons', 'Microsoft.Ui.Xaml', 'VirtualizingWrapPanel', 'Windows Presentation Foundation') {
    Add-Text "$part, in WPF UI" "$WpfUi\src\Wpf.Ui\License - $part.txt"
}
# PolySharp's package names its licence, which is the same MIT text, and ships no copy of it.
$mit = (Read-Text "$WpfUi\LICENSE") -replace '(?m)^Copyright .*$', 'Copyright (c) 2023 Sergio Pedri'
Add-Text 'PolySharp (https://github.com/Sergio0694/PolySharp)' '' $mit
foreach ($folder in $Packages.Split(';') | Where-Object { $_ } | Sort-Object -Unique) {
    $version = Split-Path -Leaf $folder
    $name = "$(Split-Path -Leaf (Split-Path $folder)) $version"
    Add-Text $name "$folder\LICENSE.TXT"
    $others = "$folder\THIRD-PARTY-NOTICES.TXT"
    if (Test-Path -LiteralPath $others) { Add-Text "What $name has of others" $others }
}

$line = '=' * 80
$parts = foreach ($text in $texts.Keys) { "$line`n$($texts[$text] -join "`n")`n$line`n`n$text`n" }
$first = "DSX Settings is a part of Desktop Subsystem for Everything, under the Apache License 2.0.`n" +
    "These are the licences of the libraries in DsxSettings.exe.`n"
$all = (@($first) + $parts) -join "`n"
[IO.File]::WriteAllText($Output, $all.Replace("`n", "`r`n"), (New-Object Text.UTF8Encoding $true))
