# Opens the settings app of Windows with two made-up distributions, and takes pictures of its list,
# of a distribution's pages, and of the first settings. It fails when the app ends or shows no window.
#
#   powershell pictures.ps1 <folder with DsxSettings.exe> <folder of the pictures>
param([Parameter(Mandatory)][string]$App, [Parameter(Mandatory)][string]$Pictures)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, UIAutomationClient, UIAutomationTypes

New-Item -ItemType Directory -Force $Pictures | Out-Null
$folder = Join-Path $env:RUNNER_TEMP 'dsx-settings'
& (Join-Path $PSScriptRoot 'sample.ps1') $App $folder

function Save-Picture($name) {
    $screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bitmap = New-Object Drawing.Bitmap $screen.Width, $screen.Height
    [Drawing.Graphics]::FromImage($bitmap).CopyFromScreen($screen.Location, [Drawing.Point]::Empty, $screen.Size)
    $bitmap.Save((Join-Path $Pictures $name))
}

# For a failure to be read from: what the stand-in for dsl answers, how Windows says the app ended,
# and what the window tells a screen reader, which is what this script looks for its rows in.
function Show-Reasons($window) {
    $ErrorActionPreference = 'Continue'
    Write-Host '== what dsl answers'
    $null | & (Join-Path $folder 'dsl.exe') settings --json --watch | Out-Host
    Write-Host '== what Windows logged of the app'
    $faults = @{ LogName = 'Application'; ProviderName = '.NET Runtime', 'Application Error'; StartTime = $started }
    Get-WinEvent -FilterHashtable $faults -ErrorAction SilentlyContinue |
        Where-Object { $_.Message -match 'DsxSettings' } | Format-List TimeCreated, Message | Out-Host
    Write-Host '== what the window has'
    if (-not $window) { Write-Host 'no window'; return }
    foreach ($one in $window.FindAll('Subtree', [Windows.Automation.Condition]::TrueCondition)) {
        Write-Host ('{0} "{1}" {2}' -f $one.Current.ControlType.ProgrammaticName, $one.Current.Name, $one.Current.ClassName)
    }
}

$started = Get-Date
$process = Start-Process -PassThru (Join-Path $folder 'settings\DsxSettings.exe')
$automation = [Windows.Automation.AutomationElement]
$own = New-Object Windows.Automation.PropertyCondition $automation::ProcessIdProperty, $process.Id
$button = New-Object Windows.Automation.PropertyCondition $automation::ControlTypeProperty, ([Windows.Automation.ControlType]::Button)
$row = $null
for ($try = 0; -not $row -and $try -lt 60; $try++) {
    Start-Sleep -Seconds 1
    if ($process.HasExited) { Show-Reasons; throw "the app ended with code $($process.ExitCode)" }
    $window = $automation::RootElement.FindFirst('Children', $own)
    if ($window) {
        $row = $window.FindAll('Descendants', $button) | Where-Object { $_.Current.Name -like 'Ubuntu 24.04*' } | Select-Object -First 1
    }
}
if (-not $row) {
    Save-Picture 'failed.png'
    Show-Reasons $window
    throw 'the window has no button to open the distribution with'
}
Save-Picture 'list.png'
$row.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
Start-Sleep -Seconds 3
if ($process.HasExited) { Show-Reasons; throw "the app ended with code $($process.ExitCode)" }
Save-Picture 'page.png'
# Each other page, by its item in the pane.
$item = New-Object Windows.Automation.PropertyCondition $automation::ControlTypeProperty, ([Windows.Automation.ControlType]::ListItem)
$items = @($window.FindAll('Descendants', $item) | Where-Object { $_.Current.ClassName -eq 'PaneItem' })
if ($items.Count -lt 9) { Show-Reasons $window; throw "the pane has $($items.Count) pages" }
for ($at = 1; $at -lt $items.Count; $at++) {
    $items[$at].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
    Start-Sleep -Seconds 2
    if ($process.HasExited) { Show-Reasons; throw "the app ended with code $($process.ExitCode) at its page $at" }
    Save-Picture "page-$at.png"
}
$process.CloseMainWindow() | Out-Null
if (-not $process.WaitForExit(20000)) { $process.Kill(); throw 'the app did not end when its window closed' }

# Whoever has no system yet is shown the first settings, over the empty list.
$folder = Join-Path $env:RUNNER_TEMP 'dsx-settings-empty'
& (Join-Path $PSScriptRoot 'sample.ps1') $App $folder -Empty
$process = Start-Process -PassThru (Join-Path $folder 'settings\DsxSettings.exe')
$own = New-Object Windows.Automation.PropertyCondition $automation::ProcessIdProperty, $process.Id
$next = $null
for ($try = 0; -not $next -and $try -lt 60; $try++) {
    Start-Sleep -Seconds 1
    if ($process.HasExited) { Show-Reasons; throw "the app ended with code $($process.ExitCode)" }
    $next = $automation::RootElement.FindFirst('Descendants', (New-Object Windows.Automation.AndCondition $own,
        (New-Object Windows.Automation.PropertyCondition $automation::AutomationIdProperty, 'NextButton')))
}
if (-not $next) { Save-Picture 'failed.png'; throw 'the first settings did not open' }
foreach ($at in 1..5) {
    Start-Sleep -Seconds 1
    Save-Picture "first-$at.png"
    if ($at -lt 5) { $next.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke() }
    if ($process.HasExited) { Show-Reasons; throw "the app ended with code $($process.ExitCode) at step $at" }
}
$process | Stop-Process -Force
