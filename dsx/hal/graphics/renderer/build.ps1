# Builds gfxstream's host renderer on Windows as one static library, dist/lib/dsx_gfx_backend.lib,
# which the subsystem's renderer program links (dsx/hal/graphics/renderer/sys), with dist/lib/dsx_gfx_backend.link naming
# the system libraries it needs. Nothing beside the program is loaded at run time.
#
# -TestLibrary also builds the shared library the renderer's own tests load
# (dist/test/gfxstream_backend.dll). Nothing ships it. -Tests builds only the tests that need no
# renderer to run (dist/test/dsx_*_test.exe), which -TestLibrary builds as well.
#
# -StaticRuntime builds the library for a program that has Visual C++'s runtime inside it (Rust's
# target feature crt-static) and does not ask the computer for one.
#
# -Platform is the machine the library is for: x64 or ARM64. Without it the library is for the
# machine that builds it. An ARM64 build on an ARM64 machine is native; on an x64 machine
# it is a cross build with Visual Studio's x64-to-ARM64 tools. On ARM64 the renderer uses
# the device's own Vulkan driver through the Vulkan loader, as on x64.
param(
    [string]$ScratchDir = "$PSScriptRoot/../../../../.scratch",
    [string]$OutDir = "",
    [string]$Config = "Release",
    [string]$Generator = "Ninja",
    [ValidateSet("x64", "ARM64")]
    [string]$Platform = "",
    [string]$Toolset = "ClangCL",
    [switch]$TestLibrary,
    [switch]$StaticRuntime,
    [switch]$Tests
)

$ErrorActionPreference = "Stop"

# The machine's own processor: PROCESSOR_ARCHITEW6432 is set when this PowerShell is
# itself emulated.
$NativeArch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
$HostIsArm64 = $NativeArch -eq "ARM64"
if (-not $Platform) {
    $Platform = if ($HostIsArm64) { "ARM64" } else { "x64" }
}
# The Visual Studio environment that compiles for $Platform on this machine.
$VcvarsName = if ($Platform -eq "ARM64") {
    if ($HostIsArm64) { "vcvarsarm64.bat" } else { "vcvarsamd64_arm64.bat" }
} else {
    if ($HostIsArm64) { "vcvarsarm64_amd64.bat" } else { "vcvars64.bat" }
}
Write-Host "Building the host graphics renderer for $Platform on a $NativeArch machine"

$ScratchPath = (Resolve-Path -Path $ScratchDir -ErrorAction SilentlyContinue)
if (-not $ScratchPath) {
    New-Item -ItemType Directory -Path $ScratchDir -Force | Out-Null
    $ScratchPath = (Resolve-Path -Path $ScratchDir).Path
} else {
    $ScratchPath = $ScratchPath.Path
}

if (-not $OutDir) {
    $OutDir = Join-Path $ScratchPath "build-host-gfxstream"
}

# Ensure source dependencies exist
$GfxstreamDir = Join-Path $ScratchPath "gfxstream"
$AemuDir = Join-Path $ScratchPath "aemu"
$AngleDir = Join-Path $ScratchPath "angle"

if ((-not (Test-Path "$GfxstreamDir/CMakeLists.txt")) -or
    (-not (Test-Path "$AemuDir/CMakeLists.txt")) -or
    (-not (Test-Path "$AngleDir/include"))) {
    Write-Host "Fetching host graphics dependencies into $ScratchPath..."
    & "$PSScriptRoot/fetch.ps1" -ScratchDir $ScratchPath
}

# Import Visual Studio environment if available
$VsPath = $null
$Vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $Vswhere) {
    $VsPath = & $Vswhere -latest -property installationPath
    if ($VsPath) {
        $Vcvars = Join-Path $VsPath "VC\Auxiliary\Build\$VcvarsName"
        if (Test-Path $Vcvars) {
            Write-Host "Initializing Visual Studio environment from $Vcvars..."
            cmd.exe /c "call `"$Vcvars`" && set" | ForEach-Object {
                if ($_ -match '^(.*?)=(.*)$') {
                    Set-Content "env:$($matches[1])" $matches[2]
                }
            }
        }
    }
}

$CMakeBin = "cmake"
if (-not (Get-Command $CMakeBin -ErrorAction SilentlyContinue)) {
    # Check Android SDK cmake candidates
    $Candidates = Get-ChildItem "$HOME/AppData/Local/Android/Sdk/cmake" -Recurse -Filter "cmake.exe" -ErrorAction SilentlyContinue
    if ($Candidates) {
        $CMakeBin = $Candidates[0].FullName
    } else {
        throw "cmake executable not found in PATH or Android SDK."
    }
}

$DistDir = Join-Path $OutDir "dist"
$ConfigureArgs = @(
    "-B", $OutDir,
    "-S", $PSScriptRoot,
    "-DSCRATCH_DIR=$ScratchPath",
    "-DDIST_DIR=$DistDir"
)

if ($StaticRuntime) {
    # Projects written for an older CMake take the setting too.
    $ConfigureArgs += @("-DCMAKE_POLICY_DEFAULT_CMP0091=NEW", "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded")
}

$HasNinja = [bool](Get-Command ninja.exe -ErrorAction SilentlyContinue)
# Visual Studio's own clang-cl comes first. Its C++ library checks the compiler's version,
# and a standalone LLVM earlier on PATH can be older than that library accepts: on the
# windows-2025-vs2026 runner, LLVM 20 met a library that wants Clang 22 and stopped every
# file with STL1000. The clang that ships with the library always matches it.
if ($VsPath) {
    $VsLlvmArch = if ($HostIsArm64) { "ARM64" } else { "x64" }
    $VsClangBin = Join-Path $VsPath "VC\Tools\Llvm\$VsLlvmArch\bin"
    if (Test-Path (Join-Path $VsClangBin "clang-cl.exe")) {
        $env:PATH = "$VsClangBin;$env:PATH"
        Write-Host "Using Visual Studio's clang-cl from $VsClangBin"
    }
}
$HasClangCl = [bool](Get-Command clang-cl.exe -ErrorAction SilentlyContinue)

# Each object carries its own debug information (/Z7): the static library is linked into
# the renderer program elsewhere, often in another CI job, where a compile-time PDB would not be found,
# and a compiler cache (ccache in CI) can cache such objects. the program's PDB is written from
# them, as gfxstream_backend.pdb was, so a crash in the renderer, or in a GPU driver it calls,
# can be read with the debugger. The test library gets a PDB of its own.
$DebugInformationFormat = "Embedded"
$ConfigureArgs += @(
    "-DCMAKE_POLICY_DEFAULT_CMP0141=NEW",
    "-DCMAKE_MSVC_DEBUG_INFORMATION_FORMAT=$DebugInformationFormat",
    "-DCMAKE_SHARED_LINKER_FLAGS_RELEASE=/DEBUG /OPT:REF /OPT:ICF"
)

if ($Generator -eq "Ninja" -and $HasNinja) {
    $ConfigureArgs += @("-G", "Ninja", "-DCMAKE_BUILD_TYPE=$Config")
    if ($HasClangCl) {
        $ConfigureArgs += @("-DCMAKE_C_COMPILER=clang-cl", "-DCMAKE_CXX_COMPILER=clang-cl")
        # clang-cl compiles for the machine it runs on unless told otherwise, and Visual
        # Studio's clang-cl on an x64 machine is an x64 program.
        $ClangTarget = if ($Platform -eq "ARM64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
        $ConfigureArgs += @("-DCMAKE_C_COMPILER_TARGET=$ClangTarget", "-DCMAKE_CXX_COMPILER_TARGET=$ClangTarget")
    }
    if ($Platform -eq "ARM64" -and -not $HostIsArm64) {
        $ConfigureArgs += @("-DCMAKE_SYSTEM_NAME=Windows", "-DCMAKE_SYSTEM_PROCESSOR=ARM64")
    }
} elseif ($Generator -match "Visual Studio") {
    $ConfigureArgs += @("-G", $Generator, "-A", $Platform)
    if ($Toolset) {
        $ConfigureArgs += @("-T", $Toolset)
    }
} elseif ($Generator) {
    $ConfigureArgs += @("-G", $Generator)
}

Write-Host "Configuring host graphics renderer with CMake..."
& $CMakeBin @ConfigureArgs
if ($LASTEXITCODE -ne 0) {
    throw "CMake configuration failed with exit code $LASTEXITCODE."
}

Write-Host "Building the renderer's static library ($Config)..."
& $CMakeBin --build $OutDir --config $Config --target dist_host_gfxstream
if ($LASTEXITCODE -ne 0) {
    throw "CMake build failed with exit code $LASTEXITCODE."
}
if ($TestLibrary) {
    Write-Host "Building the renderer's test library gfxstream_backend.dll ($Config)..."
    & $CMakeBin --build $OutDir --config $Config --target dist_host_gfxstream_test_library
    if ($LASTEXITCODE -ne 0) {
        throw "CMake build of the test library failed with exit code $LASTEXITCODE."
    }
}
if ($Tests) {
    Write-Host "Building the tests that need no renderer ($Config)..."
    & $CMakeBin --build $OutDir --config $Config --target dist_host_gfxstream_tests
    if ($LASTEXITCODE -ne 0) {
        throw "CMake build of the tests failed with exit code $LASTEXITCODE."
    }
}

$LibOutput = Join-Path $DistDir "lib/dsx_gfx_backend.lib"
$LinkList = Join-Path $DistDir "lib/dsx_gfx_backend.link"
foreach ($Made in @($LibOutput, $LinkList)) {
    if (-not (Test-Path $Made)) {
        throw "Build finished but $Made was not made."
    }
}
if ($TestLibrary -and -not (Test-Path (Join-Path $DistDir "test/gfxstream_backend.dll"))) {
    throw "Build finished but the test library gfxstream_backend.dll was not made."
}

Write-Host "Built host graphics renderer: $LibOutput ($([math]::Round((Get-Item $LibOutput).Length / 1MB, 1)) MiB)"
