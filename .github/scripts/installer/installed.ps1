# What the installer test asks of a computer with DSL, before, with and without it. Dot-source it:
#
#   . .github/scripts/installer/installed.ps1
#
# With DSW or DSG behind it, the parts that are the same for every subsystem ask it of that one.
param([ValidateSet('DSL', 'DSW', 'DSG')][string]$Of = 'DSL')

$script:Programs = "$env:ProgramFiles\$Of"
# What Windows lists it as.
$script:Product = if ($Of -eq 'DSL') { 'Desktop Subsystem for Linux' } else { $Of }
$script:Key = 'HKLM:\SOFTWARE\thisisthepy\DSL'
$script:Uninstall = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
    'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'

function Invoke-Setup([string]$Setup, [string[]]$With, [string]$Log) {
    $run = Start-Process $Setup -PassThru -ArgumentList ($With + '/log' + "`"$PWD\logs\$Log.log`"")
    $null = $run.Handle
    if (-not $run.WaitForExit(600000)) { throw "$Setup $With did not end within ten minutes" }
    if ($run.ExitCode -ne 0) { throw "$Setup $With ended with $($run.ExitCode)" }
}

# DSL's keys among the installed programs: setup's own, and that of the package inside it, which
# Windows does not list (SystemComponent).
function Get-DslKeys {
    Get-ChildItem $Uninstall -ErrorAction SilentlyContinue | Get-ItemProperty |
        Where-Object { $_.DisplayName -eq $Product }
}

# The entries of DSL that Windows lists among the installed programs.
function Get-DslEntries {
    Get-DslKeys | Where-Object { $_.SystemComponent -ne 1 }
}

# Windows lists DSL once, and no key of another version is left.
function Assert-OneDslEntry {
    $keys = @(Get-DslKeys)
    $listed = @(Get-DslEntries).Count
    if ($listed -ne 1 -or $keys.Count -ne 2) {
        $keys | Format-List PSPath, DisplayName, DisplayVersion, SystemComponent, UninstallString, QuietUninstallString | Out-Host
        throw "Windows lists $listed entries of $Product and has $($keys.Count) keys of it, not 1 and 2"
    }
}

function Get-SystemPath {
    (Get-Item 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames')
}

# A terminal opened now has this path.
function Update-Path {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
}

Add-Type -Namespace Dsl -Name Icons -MemberDefinition @'
[DllImport("shell32.dll", CharSet = CharSet.Unicode)]
public static extern uint ExtractIconEx(string file, int index, IntPtr large, IntPtr small, uint count);
'@

# How many icons a program carries.
function Get-IconCount([string]$Program) {
    [Dsl.Icons]::ExtractIconEx($Program, -1, [IntPtr]::Zero, [IntPtr]::Zero, 0)
}

function Get-DslFirewallRules {
    Get-NetFirewallApplicationFilter -PolicyStore PersistentStore |
        Where-Object { [Environment]::ExpandEnvironmentVariables($_.Program) -eq "$Programs\dsl-process.exe" } |
        Get-NetFirewallRule
}

# What Windows has of a program that it starts before another is ended, for every program of the computer.
function Get-Ends {
    $options = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options'
    $exits = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\SilentProcessExit'
    foreach ($key in @(Get-ChildItem $options, $exits -ErrorAction SilentlyContinue)) {
        foreach ($name in $key.GetValueNames()) { "$($key.PSChildName) $name $($key.GetValue($name))" }
        if (-not $key.ValueCount) { "$($key.PSChildName) is there" }
    }
}

# Windows starts DSL's program before a process of a distribution is ended, and waited for it when setup tried.
function Assert-EndsTold {
    $ends = @(Get-Ends | Where-Object { $_ -like 'dsl-process.exe *' })
    $ends | Out-Host
    foreach ($wanted in 'GlobalFlag 512', 'ReportingMode 1', 'IgnoreSelfExits 1', "MonitorProcess `"$Programs\dsl-notice.exe`" %e") {
        if ($ends -notcontains "dsl-process.exe $wanted") { throw "Windows lacks: $wanted" }
    }
    if (-not ($ends -match 'WaitsInBuild \d+\.\d+$')) { throw 'Windows was not seen to wait before it ends a program' }
}

function Get-DslProcesses {
    Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like "$Programs\*" }
}

# Whether a driver is the one of Microsoft Defender that Defender itself registers when it needs it
# and removes afterwards, whatever is installed meanwhile: by its name, and by its file, which
# Microsoft signed as a part of Defender. Defender's other drivers stay, and are compared.
function Test-DefenderDriver($Driver) {
    if ($Driver.Name -ne 'KslD') { return $false }
    $file = $Driver.PathName -replace '^\\\?\?\\'
    if (-not $file -or -not (Test-Path -LiteralPath $file)) { return $false }
    $signed = Get-AuthenticodeSignature -LiteralPath $file
    $signed.Status -eq 'Valid' -and $signed.SignerCertificate.Subject -match 'O=Microsoft Corporation' -and
        (Get-Item -LiteralPath $file).VersionInfo.ProductName -eq 'Microsoft Malware Protection'
}

# What of the computer setup could change and has to give back. A service of each user's has the
# number of their session at its end.
function Get-Computer {
    [ordered]@{
        Path = Get-SystemPath
        Services = @(Get-CimInstance Win32_Service | ForEach-Object { $_.Name -replace '_[0-9a-f]{4,}$' } | Sort-Object -Unique)
        Drivers = @(Get-CimInstance Win32_SystemDriver | Where-Object { -not (Test-DefenderDriver $_) } | ForEach-Object Name | Sort-Object -Unique)
        Ends = @(Get-Ends | Where-Object { $_ -notlike 'dsl-process.exe *' })
        ProgramFiles = (Get-Acl $env:ProgramFiles).Sddl
        # How the computer starts, such as whether it trusts test signatures (a runner of GitHub's does).
        Start = @(bcdedit.exe /enum '{current}')
        WslConfig = (Get-FileHash "$env:USERPROFILE\.wslconfig").Hash
        WslDistributions = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss' -ErrorAction SilentlyContinue |
            ForEach-Object { $_.GetValue('DistributionName') })
    }
}

# What setup adds and leaves: WinFsp, the one package with a service and a driver, whose driver has
# the time of its installation in its name.
$script:Stays = @{ Services = '^WinFsp\.Launcher$'; Drivers = '^WinFsp\+\d{8}T\d{6}Z$' }

function Assert-SameComputer($Before) {
    # Setup has nothing to do with the driver that is not compared, so its logs do not name it.
    $touched = Select-String -Path logs\*.log -Pattern '\bKslD\b' -ErrorAction SilentlyContinue
    if ($touched) { throw "setup changed a driver of Microsoft Defender: $($touched[0])" }
    $now = Get-Computer
    $changes = foreach ($what in $Before.Keys) {
        Compare-Object @($Before[$what]) @($now[$what]) | Where-Object {
            -not ($_.SideIndicator -eq '=>' -and $Stays[$what] -and $_.InputObject -match $Stays[$what])
        } | ForEach-Object {
            "$what $(if ($_.SideIndicator -eq '=>') { 'has now' } else { 'has no more' }): $($_.InputObject)"
        }
    }
    if ($changes) { throw "the computer is not as it was: $($changes -join '; ')" }
}

# Runs a program as another user of the computer, and gives what it said. It waits for the
# program alone, not for the service it leaves running.
function Invoke-As([pscredential]$User, [string]$Program, [string[]]$With) {
    $said = "$env:PUBLIC\dsl-said.txt", "$env:PUBLIC\dsl-error.txt"
    $run = Start-Process $Program -Credential $User -LoadUserProfile -WorkingDirectory $env:PUBLIC -PassThru -WindowStyle Hidden `
        -ArgumentList $With -RedirectStandardOutput $said[0] -RedirectStandardError $said[1]
    $null = $run.Handle
    if (-not $run.WaitForExit(600000)) { throw "$Program $With did not end within ten minutes" }
    $text = Get-Content $said -ErrorAction SilentlyContinue
    if ($run.ExitCode -ne 0) { throw "$Program $With ended with $($run.ExitCode): $text" }
    $text
}

# Linux of a user was shut down, and not cut off, when it last ran. The guest's first process says
# so once the distribution's systemd has powered itself off, and the log is kept until the next
# start.
function Assert-ShutDown([string]$UserFolder) {
    $said = Get-Content "$UserFolder\AppData\Local\DSL\dsl.log"
    if ($said -match 'dsl-init: .* powered off') { return }
    $said | Out-Host
    throw "Linux of $UserFolder was not shut down"
}

# Takes the subsystem away as Windows' list of apps does, and sees that nothing of it is left.
function Remove-Subsystem([string]$Log) {
    $entry = Get-DslEntries
    if ($entry.QuietUninstallString -notmatch '^"([^"]+)" (.+)$') { throw "the entry removes with $($entry.QuietUninstallString)" }
    Invoke-Setup $Matches[1] ($Matches[2] -split ' ') $Log
    $name = Split-Path $Programs -Leaf
    $left = @(
        $Programs | Where-Object { Test-Path $_ }
        Get-DslKeys | ForEach-Object PSPath
        Get-DslProcesses | ForEach-Object Name
        Get-ChildItem "$env:ProgramData\Package Cache" -Recurse -Include "$name-setup-*.exe", "$name-*.msi" -ErrorAction SilentlyContinue | ForEach-Object FullName
    )
    if ($left) { throw "the removal of $name left $($left -join ', ')" }
}

# Runs a program that is on the path with nothing on its input, and gives how it ended and what it said.
function Invoke-Start([string]$Program, [string]$Log) {
    Set-Content -LiteralPath empty.txt -Value '' -NoNewline
    $said = "$PWD\logs\$Log.txt", "$PWD\logs\$Log-errors.txt"
    $run = Start-Process $Program -PassThru -NoNewWindow -RedirectStandardInput empty.txt -RedirectStandardOutput $said[0] -RedirectStandardError $said[1]
    $null = $run.Handle
    $ended = $run.WaitForExit(180000)
    if (-not $ended) { $run.Kill($true) }
    $text = (Get-Content $said) -join "`n"
    $text | Out-Host
    if (-not $ended) { throw "$Program did not end within three minutes" }
    [pscustomobject]@{ Code = $run.ExitCode; Said = $text }
}

# Runs `dsl` as a terminal does, and gives what it said.
function Invoke-Dsl {
    $text = & dsl @args
    if ($LASTEXITCODE -ne 0) { throw "dsl $args ended with ${LASTEXITCODE}: $text" }
    $text
}

# How many distributions Windows Terminal lists for a user.
function Assert-TerminalProfiles([string]$UserFolder, [int]$Count) {
    $folder = "$UserFolder\AppData\Local\Microsoft\Windows Terminal\Fragments\DSL"
    $profiles = @(Get-Content "$folder\*.json" -ErrorAction SilentlyContinue | ConvertFrom-Json | ForEach-Object profiles)
    $profiles | Format-List | Out-Host
    if ($profiles.Count -ne $Count) { throw "$folder has $($profiles.Count) profiles, not $Count" }
    if ($profiles | Where-Object { $_.name -notlike '* (DSL)' -or $_.commandline -notlike '*dsl.exe* shell -d *' }) { throw 'a profile is not one of DSL' }
    if ($Count -eq 0 -and (Test-Path $folder)) { throw "$folder is still there" }
}
