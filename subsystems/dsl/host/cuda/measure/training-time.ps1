# Times one training script on DSL and on WSL2, the same way on both, on this computer and its GPU.
#
#   pwsh subsystems/dsl/host/cuda/measure/training-time.ps1 -WslDistribution Ubuntu-24.04 `
#       -Folder D:\training -Output D:\training\times.json
#
# It gives both systems the same text to run in `bash`, by `wsl.exe --exec` and by
# `dsl shell --`, which says when the training began and ended by the system's own clock. So
# neither the start of a system nor that of a shell is in the time. The systems take turns, each
# first as often as the other, and the first run of each is not counted: it installs the packages
# and makes the pictures.
#
# -Folder is a folder of a Windows drive, with the training script and its data, which both see
# as /mnt/<letter>/...: a data set that is on the Windows side. With -Inside each system keeps a
# copy of the script and the data in its own home folder instead. -Command is what is run there;
# without it, it is the training.py beside this script, which is copied into the folder.
#
# Both systems need `uv` and a GPU of NVIDIA's that they see. Nothing else should use the GPU
# meanwhile: what does is recorded, with the driver, the versions and the temperature before each
# run. The numbers of every run, the medians and the environment are written to -Output, and a table
# of the three subsystems is shown. WSL1 is in it without a time: it has no kernel that a driver
# of a GPU could join, so CUDA is not there. It ends
# with 0 when DSL's median is not longer than WSL2's, 1 when it is longer, and 2 when they could
# not be compared.
param(
    [Parameter(Mandatory)][string]$WslDistribution,
    [Parameter(Mandatory)][string]$Folder,
    [Parameter(Mandatory)][string]$Output,
    [string]$Command,
    [ValidateScript({ $_ -ge 2 -and $_ % 2 -eq 0 }, ErrorMessage = 'an even number of runs, so that each system is first as often')]
    [int]$Runs = 6,
    [switch]$Inside,
    # What starts a program in DSL, for a distribution that is not the default one.
    [string[]]$Dsl = @('dsl', 'shell', '--')
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'guests.ps1')

$place = (Resolve-Path -LiteralPath $Folder).Path
$seen = ConvertTo-Seen $place
if (-not $Command) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'training.py') -Destination $place
    $Command = 'uv run --quiet --script training.py --data data'
}

$systems = [ordered]@{
    'WSL2' = @('wsl.exe', '-d', $WslDistribution, '--exec')
    'DSL'  = $Dsl
}

$there = if ($Inside) { '"$HOME/dsl-training"' } else { ConvertTo-Quoted $seen }
$prepare = if ($Inside) { "mkdir -p $there && cp -r $(ConvertTo-Quoted $seen)/. $there/" } else { 'true' }
# The input of bash is this text, so the training has none.
$training = @"
$prepare && cd $there || exit 100
from=`$EPOCHREALTIME
( $Command ) < /dev/null 2>&1
code=`$?
to=`$EPOCHREALTIME
echo
echo "measured: `$from `$to `$code"
"@
$about = @'
. /etc/os-release
echo "system: $PRETTY_NAME"
echo "kernel: $(uname -srm)"
echo "processors: $(nproc)"
echo "memory: $(awk '/^MemTotal/ { print $2 }' /proc/meminfo) KiB"
echo "libc: $(getconf GNU_LIBC_VERSION)"
echo "uv: $(uv --version 2>&1)"
'@

# What the host's driver says of the first GPU, by name.
function Get-Gpu([string]$Names) {
    $line = nvidia-smi.exe "--query-gpu=$Names" --format=csv,noheader,nounits
    if ($LASTEXITCODE -ne 0) { throw 'nvidia-smi says nothing of a GPU' }
    $values = @($line)[0] -split ', '
    $gpu = [ordered]@{}
    $at = 0
    foreach ($name in $Names -split ',') { $gpu[$name] = $values[$at++] }
    $gpu
}

$windows = Get-CimInstance Win32_OperatingSystem
$environment = [ordered]@{
    date      = (Get-Date).ToString('o')
    windows   = "$($windows.Caption) $([System.Environment]::OSVersion.Version)"
    processor = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name
    memory    = "$([math]::Round($windows.TotalVisibleMemorySize / 1MB, 1)) GiB"
    power     = (powercfg.exe /getactivescheme) -join ' '
    gpu       = Get-Gpu 'name,driver_version,memory.total,power.limit,pcie.link.gen.max,pcie.link.width.max'
    gpu_users = @(nvidia-smi.exe --query-compute-apps=pid,process_name --format=csv,noheader)
    wsl       = @((wsl.exe --version | Out-String).Replace("`0", '') -split "`r?`n" | Where-Object { $_ })
    commit    = git -C $PSScriptRoot rev-parse HEAD
    command   = $Command
    data      = if ($Inside) { 'in each system' } else { "$place ($seen)" }
    scripts   = @(Get-ChildItem -LiteralPath $place -File | Where-Object Extension -in '.py', '.toml', '.lock' |
            ForEach-Object { "$($_.Name) $((Get-FileHash -LiteralPath $_.FullName).Hash)" })
    systems   = [ordered]@{}
}
foreach ($name in @($systems.Keys)) {
    $said = Invoke-Guest $systems[$name] $about
    if ($said.Code -ne 0) {
        Write-Host "$name does not run a program: $($systems[$name] -join ' ') ended with $($said.Code)"
        exit 2
    }
    $environment.systems[$name] = @($said.Text -split "`n" | Where-Object { $_ })
}

# Round 0 is not counted. The one that goes first changes with each round.
$measured = foreach ($round in 0..$Runs) {
    $order = @($systems.Keys)
    if ($round % 2) { [array]::Reverse($order) }
    foreach ($name in $order) {
        $before = Get-Gpu 'temperature.gpu,clocks.sm,memory.used,utilization.gpu'
        $said = Invoke-Guest $systems[$name] $training
        # The decimal point is the locale's.
        $found = [regex]::Match($said.Text, '(?m)^measured: (\d+)[.,](\d{6}) (\d+)[.,](\d{6}) 0$')
        if (-not $found.Success) {
            Write-Host $said.Text
            Write-Host "the training did not end well on $name"
            exit 2
        }
        $time = $found.Groups
        $seconds = ([decimal]"$($time[3])$($time[4])" - [decimal]"$($time[1])$($time[2])") / 1000000
        Write-Host ('{0,-5} {1,-5} {2,9:n3} s' -f $(if ($round) { "$round" } else { 'first' }), $name, $seconds)
        $result = [regex]::Match($said.Text, '(?m)^training: (.*)$')
        [pscustomobject]@{
            round      = $round
            system     = $name
            seconds    = $seconds
            counted    = $round -gt 0
            gpu_before = $before
            result     = if ($result.Success) { $result.Groups[1].Value | ConvertFrom-Json }
        }
    }
}

function Get-Median([decimal[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $half = [math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { $sorted[$half] } else { ($sorted[$half - 1] + $sorted[$half]) / 2 }
}
$medians = [ordered]@{}
foreach ($name in @($systems.Keys)) {
    $medians[$name] = Get-Median @($measured | Where-Object { $_.counted -and $_.system -eq $name } | ForEach-Object seconds)
}
$ratio = [math]::Round($medians['DSL'] / $medians['WSL2'], 4)
[ordered]@{
    environment = $environment
    runs        = @($measured)
    median      = $medians
    dsl_to_wsl2 = $ratio
    wsl1        = 'no CUDA there'
} | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $Output -Encoding utf8
$counted = "median of $Runs runs, from the start of the training program to its end"
@(
    [pscustomobject]@{ Subsystem = 'WSL1'; Training = 'no CUDA there'; 'Against WSL2' = 'cannot be compared' }
    foreach ($name in @($systems.Keys)) {
        [pscustomobject]@{
            Subsystem      = $name
            Training       = '{0:n3} s' -f $medians[$name]
            'Against WSL2' = '{0:n2} times as long' -f ($medians[$name] / $medians['WSL2'])
        }
    }
) | Format-Table -AutoSize | Out-String | Write-Host
Write-Host "Training: $counted"
Write-Host "written to $Output"
exit [int]($medians['DSL'] -gt $medians['WSL2'])
