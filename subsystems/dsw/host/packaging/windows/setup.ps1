# Builds DSW's setup for Windows on x64, dsw-setup-<version>-x64.exe in subsystems\dsw\target\installer:
#
#   setup.ps1 -Version 0.1.0 -Drivers <folder> [-Certificate <thumbprint>] [-Timestamp <url>]
#
# -Version is a release's (0.1.0) or a development build's (0.1.0-dev.7).
# -Drivers has the drivers of the guest, which guest/<part>/build.ps1 makes with Windows' driver kit: that of its disk
# (dswdisk.sys), of its screen (dswscreen.sys), and of its keyboard, mouse, touch and pen (dswinput.sys). They are signed
# for a test. The programs have them inside, and only the guest ever loads them: this computer trusts nothing new for it.
# -Certificate signs every program and package, as dsx\setup\package.mingw\package.ps1 says.
#
# Nothing of the guest's own system is in it, and no file of its symbols: those are read on the user's
# computer, or got there from the system's maker.
#
# It needs Rust, the .NET SDK, uv or Python, and WiX 5 (dotnet tool install wix --version 5.0.2).
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Drivers,
    [string]$Certificate,
    [string]$Timestamp
)
$ErrorActionPreference = 'Stop'

$dsw = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$root = (Resolve-Path (Join-Path $dsw '..\..')).Path
. "$root\dsx\setup\package.mingw\package.ps1"
$null = Get-PackageVersion $Version
$parts = [ordered]@{
    DSW_DISK_DRIVER = 'dswdisk.sys'
    DSW_SCREEN_DRIVER = 'dswscreen.sys'
    DSW_INPUT_DRIVER = 'dswinput.sys'
}
foreach ($name in $parts.Values) {
    # Without one of them the programs are built all the same, for a guest that lacks what it does.
    if (-not (Test-Path (Join-Path $Drivers $name) -PathType Leaf)) { throw "there is no driver $name in $Drivers" }
}

$out = Join-Path $dsw 'target\installer'
$stage = Join-Path $out 'stage'
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null

$env:DSW_VERSION = $Version
foreach ($part in $parts.GetEnumerator()) {
    Set-Item "Env:$($part.Key)" (Resolve-Path (Join-Path $Drivers $part.Value)).Path
}
try {
    & "$PSScriptRoot\build.ps1" -Out $stage
} finally {
    Remove-Item (@('DSW_VERSION') + $parts.Keys | ForEach-Object { "Env:$_" })
}

$notices = @("$root\subsystems\dsl\host\packaging\licenses\notices.py", "$stage\licenses", '--of', 'dsw', '--version', $Version,
    '--windows', '--host', 'x86_64-pc-windows-msvc')
if (Get-Command uv -ErrorAction SilentlyContinue) { uv run --no-project @notices } else { python @notices }
Assert-Success 'writing the licences'

$setup = @{
    Name = 'DSW'
    Version = $Version
    Stage = $stage
    Out = $out
    Parts = @(
        'dsw.exe'                       # the command for the guest's apps and its system
        'dsw-open.exe'                  # what an entry of the start menu runs
        'dsw-kernel.exe'                # runs the guest's kernel
        'licenses\NOTICE.txt'
        'licenses\LICENSE.txt'
        'licenses\crates.txt'
        'licenses\rust-library.html'
        'licenses\wix-ms-rl.txt'
    )
    Command = 'dsw-kernel.exe'
    Resources = 'dsw-exe-resources'
    Own = "$PSScriptRoot\setup-ui"
    PackageCode = 'afddb060-1a44-46a4-985f-fea59d78d155'
    BundleCode = 'f6a53a31-894d-41f9-adb1-738e739813b7'
    Comments = 'DSW is an independent open source project, not affiliated with or endorsed by Microsoft. Windows is a trademark of the Microsoft group of companies.'
    Certificate = $Certificate
    Timestamp = $Timestamp
}
New-SubsystemSetup @setup
