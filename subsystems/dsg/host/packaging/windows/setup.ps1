# Builds DSG's setup for Windows on x64, dsg-setup-<version>-x64.exe in subsystems\dsg\target\installer:
#
#   setup.ps1 -Version 0.1.0 -Kernel <folder> [-Certificate <thumbprint>] [-Timestamp <url>]
#
# -Version is a release's (0.1.0) or a development build's (0.1.0-dev.7).
# -Kernel is the folder with the kernel that dsx/kernel/xnu/build.sh made on Linux (kernel), its licences
# (licences) and the program it starts first (first-program, of dsx/kernel/xnu/tests/first_program.py).
# -Certificate signs every program and package, as dsx\setup\package.mingw\package.ps1 says.
#
# It needs Rust, the .NET SDK, uv or Python, and WiX 5 (dotnet tool install wix --version 5.0.2).
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Kernel,
    [string]$Certificate,
    [string]$Timestamp
)
$ErrorActionPreference = 'Stop'

$dsg = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$root = (Resolve-Path (Join-Path $dsg '..\..')).Path
. "$root\dsx\setup\package.mingw\package.ps1"
$null = Get-PackageVersion $Version

$out = Join-Path $dsg 'target\installer'
$stage = Join-Path $out 'stage'
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null

# The C library is inside the programs: a new Windows does not have the one they would need beside them.
$target = 'x86_64-pc-windows-msvc'
$flags = $env:RUSTFLAGS
$env:DSG_VERSION = $Version
$env:RUSTFLAGS = "$flags -C target-feature=+crt-static".Trim()
try {
    cargo build --release --locked --target $target --manifest-path "$dsg\Cargo.toml" -p dsg-host-kernel --bin dsg-kernel --bin dsg-process
    Assert-Success "building DSG's programs"
} finally {
    $env:RUSTFLAGS = $flags
    Remove-Item Env:DSG_VERSION
}
Copy-Item "$dsg\target\$target\release\dsg-kernel.exe", "$dsg\target\$target\release\dsg-process.exe" $stage
Copy-Item "$Kernel\kernel" "$stage\dsg-xnu"
Copy-Item "$Kernel\first-program" "$stage\dsg-first-program"

$notices = @("$root\subsystems\dsl\host\packaging\licenses\notices.py", "$stage\licenses", '--of', 'dsg', '--version', $Version,
    '--windows', '--host', $target, '--kernel', "$Kernel\licences")
if (Get-Command uv -ErrorAction SilentlyContinue) { uv run --no-project @notices } else { python @notices }
Assert-Success 'writing the licences'

$setup = @{
    Name = 'DSG'
    Version = $Version
    Stage = $stage
    Out = $out
    Parts = @(
        'dsg-kernel.exe'                # runs the guest's kernel
        'dsg-process.exe'               # each process of the guest
        'dsg-xnu'                       # the guest's kernel
        'dsg-first-program'             # what it starts first
        'licenses\NOTICE.txt'
        'licenses\LICENSE.txt'
        'licenses\crates.txt'
        'licenses\rust-library.html'
        'licenses\xnu.txt'
        'licenses\libpthread.txt'
        'licenses\bearssl.txt'
        'licenses\monocypher.md'
        'licenses\minidarwin.txt'
        'licenses\wix-ms-rl.txt'
    )
    Command = 'dsg-kernel.exe'
    Resources = 'dsg-exe-resources'
    Own = "$PSScriptRoot\setup-ui"
    PackageCode = '7fc85b6e-7987-4c3a-9f2a-287bbd0ecd9a'
    BundleCode = '48be968a-e7bd-4be7-8876-45a11cb4131b'
    Comments = 'DSG is an independent open source project, not affiliated with or endorsed by Apple or Microsoft. macOS is a trademark of Apple Inc., registered in the U.S. and other countries.'
    Certificate = $Certificate
    Timestamp = $Timestamp
}
New-SubsystemSetup @setup
