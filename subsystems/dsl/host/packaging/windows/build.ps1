# Builds DSL's setup for Windows:
#
#   build.ps1 -Version 0.1.0 -Kernel <vmlinux> -FirstFiles <dsl-first-files.cpio> -Cuda <folder>
#             -Graphics <folder> -Renderer <folder> -XServer <folder>
#             [-Arch x64|arm64] [-Settings <folder>] [-Certificate <thumbprint>] [-Timestamp <url>]
#             [-Pieces <folder of the lists of system-pieces.sh>]
#
# It builds the host's programs and the setup screens, puts everything an installed DSL has in
# target\installer\stage, checks that nothing is missing, and makes dsl-<version>-<arch>.msi and
# setup-<version>-<arch>.exe in target\installer. The kernel, the guest's first files, its CUDA
# libraries, its graphics driver and its X server are built on Linux (subsystems/dsl/kernel/build.sh,
# guest/first-files.sh, guest/cuda/libraries.sh, guest/graphics/driver.sh and guest/x11/server.sh). The
# renderer is the folder dist\lib that dsx/hal/graphics/renderer/build.ps1 -StaticRuntime makes for
# the same processor. The folder of the settings app is what its own build makes.
#
# -Version is a release's (0.1.0) or a development build's (0.1.0-dev.7).
# -Certificate signs every program, library and package with the certificate of that thumbprint in
# the user's or the computer's store. The key stays where the store has it. Without one nothing is
# signed.
#
# It needs Rust, the .NET SDK, uv or Python, and WiX 5 (dotnet tool install wix --version 5.0.2).
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Kernel,
    [Parameter(Mandatory)][string]$FirstFiles,
    [Parameter(Mandatory)][string]$Cuda,
    [Parameter(Mandatory)][string]$Graphics,
    [Parameter(Mandatory)][string]$Renderer,
    [Parameter(Mandatory)][string]$XServer,
    [ValidateSet("x64", "arm64")][string]$Arch = "x64",
    [string]$Settings,
    [string]$Pieces,
    [string]$Certificate,
    [string]$Timestamp
)
$ErrorActionPreference = "Stop"

. (Join-Path $PSScriptRoot '..\..\..\..\..\dsx\setup\package.mingw\package.ps1')
$packageVersion = Get-PackageVersion $Version

$dsl = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$root = (Resolve-Path (Join-Path $dsl "..\..")).Path
$out = Join-Path $dsl "target\installer"
$stage = Join-Path $out "stage"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null

# --- The host's programs. The C library is inside them: a new Windows does not have the one they
# would need beside them.
$target = if ($Arch -eq "arm64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
$flags = $env:RUSTFLAGS
$env:DSL_VERSION = $Version
$env:RUSTFLAGS = "$flags -C target-feature=+crt-static".Trim()
try {
    cargo build --release --target $target --manifest-path "$dsl\Cargo.toml" -p dsl-host-core -p dsl-host-cuda -p dsl-host-kernel --bins
    Assert-Success "building DSL's programs"
    # Only the program that draws has the renderer in it.
    $env:DSX_GFX_BACKEND_DIR = (Resolve-Path $Renderer).Path
    cargo build --release --target $target --manifest-path "$dsl\Cargo.toml" -p dsl-gfx --features gfxstream
    Assert-Success "building dsl-gfx"
    cargo build --release --target $target --manifest-path "$dsl\Cargo.toml" -p dsl-setup-actions --lib
    Assert-Success "building setup's actions"
} finally {
    $env:RUSTFLAGS = $flags
    Remove-Item Env:DSL_VERSION
    Remove-Item Env:DSX_GFX_BACKEND_DIR -ErrorAction SilentlyContinue
}
$own = "$dsl\target\$target\release"
Copy-Item "$own\dsl.exe", "$own\dsl-hostd.exe", "$own\dsl-open.exe", "$own\dsl-wm.exe", "$own\dsl-app-window.exe", "$own\dsl-cuda.exe", "$own\dsl-gfx.exe", "$own\dsl-kernel.exe", "$own\dsl-process.exe", "$own\dsl-notice.exe" $stage
$actions = Join-Path $out "dsl_setup_actions.dll"
Copy-Item "$own\dsl_setup_actions.dll" $actions

# --- The guest's files.
Copy-Item $Kernel "$stage\vmlinux"
Copy-Item $FirstFiles "$stage\dsl-first-files.cpio"
# The lists of the distributions that come in pieces.
if ($Pieces) { Copy-Item "$Pieces\*.pieces" $stage }
New-Item -ItemType Directory "$stage\cuda" | Out-Null
Copy-Item "$Cuda\*" "$stage\cuda"
New-Item -ItemType Directory "$stage\graphics" | Out-Null
Copy-Item "$Graphics\*" "$stage\graphics"
Copy-Item -Recurse $XServer "$stage\x-server"
if ($Settings) { Copy-Item -Recurse $Settings "$stage\settings" }

# --- The licences.
$notices = @("$dsl\host\packaging\licenses\notices.py", "$stage\licenses", "--version", $Version, "--windows", "--host", $target,
    "--guest", $(if ($Arch -eq "arm64") { "aarch64-unknown-linux-musl" } else { "x86_64-unknown-linux-musl" }))
if (Get-Command uv -ErrorAction SilentlyContinue) { uv run --no-project @notices } else { python @notices }
Assert-Success "writing the licences"

# --- What an installed DSL opens, by the names it opens it with.
$parts = @(
    "dsl.exe"                       # the command, and what opens a distribution's shell
    "dsl-hostd.exe"                 # each user's service
    "dsl-open.exe"                  # opens a file of the host in a distribution's app
    "dsl-wm.exe"                    # places the windows of the distributions' apps
    "dsl-app-window.exe"            # has the windows of one app
    "dsl-cuda.exe"                  # calls the NVIDIA driver for the distributions
    "dsl-gfx.exe"                   # draws for the apps that use the GPU
    "dsl-kernel.exe"                # runs the guest's kernel
    "dsl-process.exe"               # each process of a distribution
    "dsl-notice.exe"                # is started before one of those is ended from outside
    "vmlinux"                       # the guest's kernel
    "dsl-first-files.cpio"          # the guest's first program and DSL's parts of it
    "cuda\libcuda.so.1"             # what a distribution's programs load CUDA by
    "cuda\libnvidia-ml.so.1"        # and NVML
    "cuda\libcudart.so.12"          # and the CUDA runtime
    "cuda\libcudart.so.13"          # that of programs made with CUDA 13
    "cuda\libcublas.so.12"          # and its products of matrices
    "cuda\libcublas.so.13"
    "cuda\libcublasLt.so.12"
    "cuda\libcublasLt.so.13"
    "cuda\libcudnn.so.9"            # and the layers of a network
    "cuda\libcufft.so.11"           # and transforms
    "cuda\libcufft.so.12"
    "cuda\libcusparse.so.12"        # and sparse matrices
    "cuda\libcusolver.so.11"        # and systems of equations
    "cuda\libcusolver.so.12"
    "cuda\dsl-audit.so"             # what has them take it instead of one they come with
    "cuda\dsl-again.so"             # the same for programs started in a container later
    "cuda\dsl-gpu"                  # what a container finds as nvidia-smi
    "cuda\dsl-cuda-services"        # finds the services that come with a runtime of their own
    "graphics\libvulkan_dsl.so"     # the Vulkan driver of a distribution's programs
    "x-server\Xwayland"             # shows the X11 apps of a distribution without an X server
    "x-server\xkbcomp"              # reads the keyboards' layouts for it
    "x-server\xkb\rules\evdev"      # which are these
    "x-server\dri\swrast_dri.so"    # says what an app may draw with OpenGL in
    "licenses\NOTICE.txt"
    "licenses\LICENSE.txt"
    "licenses\gpl-2.0.txt"
    "licenses\crates.txt"
    "licenses\rust-library.html"
    "licenses\guest-libraries.txt"
    "licenses\x-server.txt"
    "licenses\wix-ms-rl.txt"
    "licenses\winfsp.txt"
    "licenses\graphics.txt"
)
if ($Settings) {
    $parts += "settings\DsxSettings.exe", "settings\DsxSettings.exe.config", "settings\NOTICE.txt"
}
$missing = $parts | Where-Object {
    $file = Get-Item (Join-Path $stage $_) -ErrorAction SilentlyContinue
    -not $file -or $file.Length -eq 0
}
if ($missing) { throw "the package would be without $($missing -join ', ')" }
$machine = if ($Arch -eq "arm64") { 0xB7 } else { 0x3E }
$header = [byte[]]::new(20)
$stream = [System.IO.File]::OpenRead("$stage\vmlinux")
try { $stream.ReadExactly($header, 0, 20) } finally { $stream.Dispose() }
if ([System.BitConverter]::ToUInt16($header, 18) -ne $machine) { throw "$Kernel is not a kernel for $Arch" }
Assert-Programs $stage $Version 'dsl-exe-resources'

# --- The setup screens.
$screens = Join-Path $out "setup-ui"
dotnet build "$PSScriptRoot\setup-ui\DslSetup.csproj" -c Release -o $screens "-p:Version=$packageVersion" "-p:InformationalVersion=$Version"
Assert-Success "building the setup screens"

# --- WiX's extensions and WinFsp's package, downloaded once.
$bal = Get-WixExtension "wixtoolset.bal.wixext" "WixToolset.BootstrapperApplications.wixext.dll" "$out\downloads"
$util = Get-WixExtension "wixtoolset.util.wixext" "WixToolset.Util.wixext.dll" "$out\downloads"
$pin = Get-Content -Raw "$PSScriptRoot\winfsp.json" | ConvertFrom-Json
$winfsp = Join-Path $out "downloads\winfsp-$($pin.version).msi"
if (-not (Test-Path $winfsp)) { Invoke-WebRequest $pin.url -OutFile $winfsp }
$sum = (Get-FileHash -Algorithm SHA256 $winfsp).Hash
if ($sum -ne $pin.sha256) {
    Remove-Item $winfsp
    throw "WinFsp's package has the SHA-256 $sum, and winfsp.json has $($pin.sha256)"
}

# --- Signing.
$signing = @{ Certificate = $Certificate; Timestamp = $Timestamp; Name = "Desktop Subsystem for Linux" }
Set-Signature @signing (@(Get-ChildItem $stage -Recurse -Include *.exe, *.dll | ForEach-Object FullName) + $actions + "$screens\DslSetup.exe")

# --- The package and setup.exe.
$msi = Join-Path $out "dsl-$Version-$Arch.msi"
$setup = Join-Path $out "setup-$Version-$Arch.exe"
$common = @("-arch", $Arch, "-d", "Arch=$Arch", "-d", "Version=$packageVersion", "-d", "ProductName=Desktop Subsystem for Linux")
Push-Location $PSScriptRoot
try {
    $app = if ($Settings) { @("-d", "Settings=1") } else { @() }
    # Whether Windows may start a program of DSL's as another ends: one that is signed, or of a development build.
    $ends = if ($Certificate -or $Version -match '-dev\.') { 1 } else { 0 }
    Invoke-Wix "building the package" (@("build") + $common + @("-ext", $util, "-d", "SourceDir=$stage", "-d", "Actions=$actions") +
        $app + @("-d", "Ends=$ends", "dsl.wxs", "-o", $msi))
    Assert-Packaged $msi $stage
    Set-Signature @signing $msi
    Invoke-Wix "building setup.exe" (@("build") + $common + @("-ext", $bal, "-ext", $util, "-d", "MsiPath=$msi", "-d", "SetupUiDir=$screens",
        "-d", "WinFspMsi=$winfsp", "-d", "WinFspVersion=$($pin.version)", "bundle.wxs", "-o", $setup))
    Set-SetupSignature @signing $setup (Join-Path $out "engine.exe")
} finally { Pop-Location }
Write-Host "built $msi and $setup"
