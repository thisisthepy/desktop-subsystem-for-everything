# What every subsystem's setup for Windows is made with. A subsystem's build script takes it in:
#
#   . <this file>
#
# New-SubsystemSetup makes the whole setup.exe of a subsystem that package.wxs is the package of. The rest are its
# steps, for one that has a package of its own.
#
# It needs PowerShell 7, the .NET SDK, WiX 5 (dotnet tool install wix --version 5.0.2) and, for
# New-SubsystemSetup, Rust.

# Ends the build when the program that ran last failed.
function Assert-Success([string]$what) {
    if ($LASTEXITCODE -ne 0) { throw "$what failed with exit code $LASTEXITCODE" }
}

# Runs WiX. What it warns of is a package that is not what this script asked for, so a warning
# fails the build as an error does.
function Invoke-Wix([string]$what, [string[]]$with) {
    wix @with 2>&1 | ForEach-Object { "$_" } | Tee-Object -Variable said | Out-Host
    Assert-Success $what
    $warnings = @($said | Where-Object { $_ -match 'warning\s+WIX\d+' })
    if ($warnings) { throw "$what gave $($warnings.Count) warning(s): $($warnings -join '; ')" }
}

# The files the package $msi installs, by their paths in its folder INSTALLFOLDER, with their sizes.
function Get-PackagedFiles([string]$msi) {
    $call = { param($of, $name, $how, $with) $of.GetType().InvokeMember($name, $how, $null, $of, $with) }
    # The package's file is held until the last of these is let go.
    $free = { param($of) $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($of) }
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = & $call $installer OpenDatabase InvokeMethod @($msi, 0)
    $read = {
        param($query, $columns)
        $view = & $call $database OpenView InvokeMethod @($query)
        $null = & $call $view Execute InvokeMethod $null
        while ($row = & $call $view Fetch InvokeMethod $null) {
            , @(foreach ($column in 1..$columns) { & $call $row StringData GetProperty @([int]$column) })
            & $free $row
        }
        $null = & $call $view Close InvokeMethod $null
        & $free $view
    }
    try {
        $above = @{}; $named = @{}
        foreach ($row in & $read 'SELECT `Directory`, `Directory_Parent`, `DefaultDir` FROM `Directory`' 3) {
            $above[$row[0]] = $row[1]
            # "<short>|<long>", and after a colon the name in the source.
            $named[$row[0]] = (($row[2] -split ':')[0] -split '\|')[-1]
        }
        foreach ($row in & $read 'SELECT `File`.`FileName`, `File`.`FileSize`, `Component`.`Directory_` FROM `File`, `Component` WHERE `File`.`Component_` = `Component`.`Component`' 3) {
            $path = ($row[0] -split '\|')[-1]
            for ($at = $row[2]; $at -ne 'INSTALLFOLDER'; $at = $above[$at]) {
                if (-not $at) { throw "$msi installs $path outside its folder" }
                $path = "$($named[$at])\$path"
            }
            "$path $($row[1])"
        }
    } finally {
        & $free $database
        & $free $installer
    }
}

# The version of a package for the release or the development build $Version (0.1.0 or 0.1.0-dev.7).
#
# A development build is newer than the release before the one it leads to, and older than that
# one: its number is the fourth of the version, after the release before.
function Get-PackageVersion([string]$Version) {
    if ($Version -match '^(\d+)\.(\d+)\.(\d+)-dev\.(\d+)$') {
        $major = [int]$Matches[1]; $minor = [int]$Matches[2]; $patch = [int]$Matches[3]; $build = [int]$Matches[4]
        if ($build -gt 65535) { throw "the development build number $build is above 65535, which a package's version cannot hold" }
        if ($patch -gt 0) { $patch -= 1 }
        elseif ($minor -gt 0) { $minor -= 1; $patch = 65534 }
        elseif ($major -gt 0) { $major -= 1; $minor = 255; $patch = 65534 }
        else { throw "$Version leads to no release" }
        return "$major.$minor.$patch.$build"
    } elseif ($Version -match '^\d+\.\d+\.\d+$') {
        return $Version
    } else {
        throw "$Version is neither a release's version (0.1.0) nor a development build's (0.1.0-dev.7)"
    }
}

# Every program in the folder $Stage starts on a new Windows, and carries what Windows shows of one: a name, its
# product, the version $Version and an icon, which $Resources gives in its build script.
Add-Type -Namespace Dsx -Name Icons -MemberDefinition @'
[DllImport("shell32.dll", CharSet = CharSet.Unicode)]
public static extern uint ExtractIconEx(string file, int index, IntPtr large, IntPtr small, uint count);
'@
function Assert-Programs([string]$Stage, [string]$Version, [string]$Resources) {
    foreach ($program in Get-ChildItem $Stage -Filter *.exe) {
        $bytes = [System.Text.Encoding]::Latin1.GetString([System.IO.File]::ReadAllBytes($program.FullName))
        if ($bytes -match "VCRUNTIME140") { throw "$($program.Name) needs the Visual C++ runtime, which Windows does not come with" }
    }
    foreach ($program in Get-ChildItem $Stage -Recurse -Filter *.exe) {
        $says = $program.VersionInfo
        $lacks = @(
            if (-not $says.FileDescription -or $says.FileDescription -match '\.exe$') { "a name" }
            if (-not $says.ProductName) { "a product" }
            if ($says.CompanyName -ne "ThisIsThePy") { "its publisher" }
            if ($says.ProductVersion -ne $Version) { "the version $Version (it says '$($says.ProductVersion)')" }
            if ([Dsx.Icons]::ExtractIconEx($program.FullName, -1, [IntPtr]::Zero, [IntPtr]::Zero, 0) -eq 0) { "an icon" }
        )
        if ($lacks) { throw "$($program.Name) does not carry $($lacks -join ', '): give it $Resources in its build script" }
    }
}

# The library $Library of WiX's extension $Package, downloaded into the folder $Into once.
function Get-WixExtension([string]$Package, [string]$Library, [string]$Into) {
    $folder = Join-Path $Into "$Package-5.0.2"
    $file = Join-Path $folder "wixext5\$Library"
    if (-not (Test-Path $file)) {
        New-Item -ItemType Directory -Force $folder | Out-Null
        Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/$Package/5.0.2/$Package.5.0.2.nupkg" -OutFile "$folder\package.zip"
        Expand-Archive "$folder\package.zip" $folder -Force
    }
    $file
}

# Signs $Files as $Name with the certificate of the thumbprint $Certificate, whose key stays in the store that has
# it. Without one nothing is signed.
function Set-Signature([string[]]$Files, [string]$Certificate, [string]$Timestamp, [string]$Name) {
    if (-not $Certificate) { return }
    $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" |
        Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
    if (-not $signtool) { throw "signing needs signtool.exe of the Windows SDK" }
    $place = if (Test-Path "Cert:\LocalMachine\My\$Certificate") { @("/sm") } else { @() }
    $time = if ($Timestamp) { @("/tr", $Timestamp, "/td", "sha256") } else { @() }
    & $signtool.FullName sign /q /fd sha256 /sha1 $Certificate @place @time /d $Name @Files
    Assert-Success "signing $($Files -join ', ')"
}

# Signs $Setup. The engine inside it runs by itself too, as the installed entry that repairs and removes, so it
# has a signature of its own. $Engine is a file for it meanwhile.
function Set-SetupSignature([string]$Setup, [string]$Engine, [string]$Certificate, [string]$Timestamp, [string]$Name) {
    if (-not $Certificate) { return }
    $signing = @{ Certificate = $Certificate; Timestamp = $Timestamp; Name = $Name }
    Invoke-Wix "taking the engine out" @("burn", "detach", $Setup, "-engine", $Engine)
    Set-Signature @signing $Engine
    Invoke-Wix "putting the engine back" @("burn", "reattach", $Setup, "-engine", $Engine, "-o", $Setup)
    Set-Signature @signing $Setup
}

# The package $Msi has every file of the folder $Stage it was made from, and no other.
function Assert-Packaged([string]$Msi, [string]$Stage) {
    $wanted = @(Get-ChildItem $Stage -Recurse -File | ForEach-Object { "$([IO.Path]::GetRelativePath($Stage, $_.FullName)) $($_.Length)" })
    $packaged = @(Get-PackagedFiles $Msi)
    $differ = @(Compare-Object $wanted $packaged | ForEach-Object {
        "$($_.InputObject) $(if ($_.SideIndicator -eq '=>') { 'only in the package' } else { 'missing from it' })"
    })
    if ($differ) { throw "the package's files are not those of the stage: $($differ -join ', ')" }
    Write-Host "the package has $($packaged.Count) files, all of the stage's"
}

# Makes $Out\<name>-setup-<version>-x64.exe, with the name in small letters, and the package in it:
#
#   Name          what the subsystem is called, such as DSX: its folder in Program Files too
#   Version       a release's (0.1.0) or a development build's (0.1.0-dev.7)
#   Stage         the folder with all that is installed, each program with its name, version and icon
#   Parts         the files that have to be there
#   Command       the program among them that the user starts
#   Resources     what gives a program its name, for the one who reads that a name is missing
#   Own           the folder with the subsystem's part of the setup screens (setup-ui\SubsystemSetup.csproj)
#   PackageCode, BundleCode
#                 the upgrade codes, by which Windows knows a newer version of the same: never to be changed
#   Comments      what the list of installed apps says of it
#   Certificate, Timestamp
#                 as in Set-Signature
function New-SubsystemSetup {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Version,
        [Parameter(Mandatory)][string]$Stage,
        [Parameter(Mandatory)][string[]]$Parts,
        [Parameter(Mandatory)][string]$Command,
        [Parameter(Mandatory)][string]$Resources,
        [Parameter(Mandatory)][string]$Own,
        [Parameter(Mandatory)][guid]$PackageCode,
        [Parameter(Mandatory)][guid]$BundleCode,
        [Parameter(Mandatory)][string]$Comments,
        [Parameter(Mandatory)][string]$Out,
        [string]$Certificate,
        [string]$Timestamp
    )
    $here = $PSScriptRoot
    $dsx = (Resolve-Path (Join-Path $here "..\..")).Path
    $packageVersion = Get-PackageVersion $Version
    $missing = $Parts | Where-Object {
        $file = Get-Item (Join-Path $Stage $_) -ErrorAction SilentlyContinue
        -not $file -or $file.Length -eq 0
    }
    if ($missing) { throw "the package would be without $($missing -join ', ')" }
    Assert-Programs $Stage $Version $Resources

    # The C library is inside the library too: Windows Installer loads it on a computer that may have none.
    $target = "x86_64-pc-windows-msvc"
    $flags = $env:RUSTFLAGS
    $env:RUSTFLAGS = "$flags -C target-feature=+crt-static".Trim()
    try {
        cargo build --release --locked --target $target --manifest-path "$dsx\Cargo.toml" -p dsx-setup-actions --lib
        Assert-Success "building setup's action"
    } finally {
        $env:RUSTFLAGS = $flags
    }
    $actions = Join-Path $Out "dsx_setup_actions.dll"
    Copy-Item "$dsx\target\$target\release\dsx_setup_actions.dll" $actions

    $screens = Join-Path $Out "setup-ui"
    dotnet build "$here\setup-ui\SubsystemSetup.csproj" -c Release -o $screens "-p:Subsystem=$Name" "-p:OwnFolder=$Own" `
        "-p:Version=$packageVersion" "-p:InformationalVersion=$Version" | Out-Host
    Assert-Success "building the setup screens"
    $bal = Get-WixExtension "wixtoolset.bal.wixext" "WixToolset.BootstrapperApplications.wixext.dll" "$Out\downloads"

    $signing = @{ Certificate = $Certificate; Timestamp = $Timestamp; Name = $Name }
    Set-Signature @signing (@(Get-ChildItem $Stage -Recurse -Include *.exe, *.dll | ForEach-Object FullName) + $actions + "$screens\SubsystemSetup.exe")

    $file = $Name.ToLowerInvariant()
    $msi = Join-Path $Out "$file-$Version-x64.msi"
    $setup = Join-Path $Out "$file-setup-$Version-x64.exe"
    $common = @("-arch", "x64", "-d", "Version=$packageVersion", "-d", "Name=$Name")
    Invoke-Wix "building the package" (@("build") + $common + @("-d", "Comments=$Comments", "-d", "UpgradeCode=$PackageCode",
        "-d", "SourceDir=$Stage", "-d", "Command=$Command", "-d", "Actions=$actions", "$here\package.wxs", "-o", $msi))
    Assert-Packaged $msi $Stage
    Set-Signature @signing $msi
    # 0x8664 is x64: a computer that emulates it runs no x64 guest.
    Invoke-Wix "building setup.exe" (@("build") + $common + @("-ext", $bal, "-d", "Arch=x64", "-d", "NativeMachine=34404",
        "-d", "UpgradeCode=$BundleCode", "-d", "Icon=$Own\..\resources\logo.ico", "-d", "MsiPath=$msi", "-d", "SetupUiDir=$screens",
        "$here\bundle.wxs", "-o", $setup))
    Set-SetupSignature @signing $setup (Join-Path $Out "engine.exe")
    Write-Host "built $msi and $setup"
}
