# Whether programs compute on the GPU in DSL as they do in WSL2, and how fast: from an installed DSL to a
# training, in one go, on a Windows computer with a GPU of NVIDIA's.
#
#   pwsh subsystems/dsl/host/cuda/measure/cuda-check.ps1 -WslDistribution Ubuntu-24.04 `
#       -Folder D:\cuda-check
#
# It runs as the ordinary user, and so does all it starts. It does this, and stops with the reason at the
# first of the first two that fails:
#
# 1. It looks at the computer: the GPU and its driver, and DSL. With -Installer it first installs DSL by
#    that file, for which Windows asks an administrator. DSL's default distribution has to have been
#    opened once, for its user.
# 2. In DSL and in WSL2 it puts `uv` into a folder of its own in the user's home, `~/dsl-cuda-check`, where
#    everything that it fetches goes too. Nothing else of the two systems changes.
# 3. It runs the driver's library alone (first.py), PyTorch made with CUDA 13 and with CUDA 12
#    (check_torch.py), and TensorFlow (check_tensorflow.py), as they are published. -Programs takes some of
#    them.
# 4. It times one training on both in turns (training-time.ps1), whose files are in -Folder. -Runs 0 leaves
#    it out.
#
# The programs take about 9 GB in each system, and NVIDIA's libraries for Windows that DSL fetches about 5
# more. The first run takes most of its time to fetch them. A second one uses what is there.
# -Remove takes away the folder in both systems and does nothing else; `dsl cuda-packages remove --all` takes
# away what DSL fetched.
#
# How to read it:
#
# - The first table has each check: `ok`, `WRONG` with the reason below the table, or `-` when it did not come
#   so far. A check that is WRONG on both is the program's or this script's fault. One that is WRONG on DSL
#   alone is DSL's.
# - The second has the times, and how many times as long DSL takes as WSL2. 1.00 is alike, less is faster.
#   Those `until the call returns` are what a call costs the program. The others have the GPU's work in them.
# - The third is the training, which decides whether DSL is slower.
# - WSL1 has no CUDA at all.
#
# Everything, with every line the programs wrote, is in results.json in -Folder. It ends with 0 when all of it is
# right on DSL and the training takes no longer than on WSL2, with 1 when not, and with 2 when it could not
# be looked at.
param(
    [Parameter(Mandatory)][string]$WslDistribution,
    [Parameter(Mandatory)][string]$Folder,
    [string]$Installer,
    [ValidateSet('driver', 'torch-cuda13', 'torch-cuda12', 'tensorflow')]
    [string[]]$Programs = @('driver', 'torch-cuda13', 'torch-cuda12', 'tensorflow'),
    [int]$Runs = 6,
    [switch]$Remove,
    # What starts a program in DSL, for a distribution that is not the default one.
    [string[]]$Dsl = @('dsl', 'shell', '--')
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'guests.ps1')

$systems = [ordered]@{
    'WSL2' = @('wsl.exe', '-d', $WslDistribution, '--exec')
    'DSL'  = $Dsl
}
function Stop-Check([string]$Why) { Write-Host $Why; exit 2 }

# --- 1. The computer.
if ($Installer -and -not $Remove) {
    Write-Host "installing DSL by $Installer"
    $setup = Start-Process -FilePath $Installer -ArgumentList '/quiet', '/norestart' -Wait -PassThru
    if ($setup.ExitCode -notin 0, 3010) { Stop-Check "the installation ended with $($setup.ExitCode)" }
    # This process has the path from before.
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' +
        [Environment]::GetEnvironmentVariable('Path', 'User')
}
if (-not (Get-Command $Dsl[0] -ErrorAction SilentlyContinue)) {
    Stop-Check 'DSL is not installed: give its installer with -Installer'
}
$gpu = $null
if (Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue) {
    $gpu = @(nvidia-smi.exe --query-gpu=name,driver_version,memory.total,memory.free --format=csv,noheader)
}
if (-not $gpu) { Stop-Check 'this computer has no GPU of NVIDIA''s with a driver' }
$gpu | ForEach-Object { Write-Host "GPU: $_" }

foreach ($name in $systems.Keys) {
    $said = Invoke-Guest $systems[$name] 'echo "user: $(id -un)"; . /etc/os-release; echo "$PRETTY_NAME"'
    if ($said.Code -ne 0) {
        Stop-Check ("$name does not run a program: $($systems[$name] -join ' ') ended with $($said.Code). " +
            'A distribution of DSL has to be opened once by `dsl shell`, for its user.')
    }
    Write-Host "${name}: $($said.Text.Trim() -replace "`n", ', ')"
}
if ($Remove) {
    foreach ($name in $systems.Keys) {
        $said = Invoke-Guest $systems[$name] 'rm -rf "$HOME/dsl-cuda-check"'
        Write-Host "$name removed: $($said.Code -eq 0)"
    }
    exit 0
}

# --- 2. What the programs need.
$null = New-Item -ItemType Directory -Force -Path $Folder
$place = (Resolve-Path -LiteralPath $Folder).Path
$seen = ConvertTo-Quoted (ConvertTo-Seen $place)
foreach ($file in 'first.py', 'check_torch.py', 'check_tensorflow.py', 'training.py') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $place -Force
}
$surroundings = @"
here="`$HOME/dsl-cuda-check"
mkdir -p "`$here" || exit 100
export UV_INSTALL_DIR="`$here/bin" UV_CACHE_DIR="`$here/cache" UV_PYTHON_INSTALL_DIR="`$here/python"
export UV_NO_MODIFY_PATH=1 PATH="`$here/bin:`$PATH"
cd $seen || exit 101
"@
$prepare = @'
if [ ! -x "$here/bin/uv" ]; then
    if command -v curl > /dev/null; then curl -LsSf https://astral.sh/uv/install.sh | sh
    else wget -qO- https://astral.sh/uv/install.sh | sh; fi
fi
uv --version && uv python install 3.13
'@
foreach ($name in $systems.Keys) {
    $said = Invoke-Guest $systems[$name] "$surroundings`n( $prepare ) 2>&1"
    if ($said.Code -ne 0) {
        Write-Host $said.Text
        Stop-Check "$name could not get uv"
    }
}

# --- 3. The programs.
$uv = 'uv run --no-project --python 3.13'
$commands = [ordered]@{
    'driver'       = "$uv python first.py"
    'torch-cuda13' = "$uv --with torch==2.16.0 --with numpy python check_torch.py"
    'torch-cuda12' = "$uv --index https://download.pytorch.org/whl/cu126 --index-strategy unsafe-best-match " +
        '--with torch==2.9.1+cu126 --with numpy python check_torch.py'
    'tensorflow'   = "$uv --with 'tensorflow[and-cuda]==2.22.1' python check_tensorflow.py"
}
$checks = [ordered]@{}
$times = [ordered]@{}
$ended = [ordered]@{}
$wrong = @()
foreach ($program in $commands.Keys | Where-Object { $_ -in $Programs }) {
    foreach ($name in $systems.Keys) {
        Write-Host "$program on $name"
        $said = Invoke-Guest $systems[$name] "$surroundings`n( $($commands[$program]) ) < /dev/null 2>&1"
        $ended["$program on $name"] = [ordered]@{ code = $said.Code; lines = @($said.Text -split "`n") }
        $found = 0
        foreach ($line in $said.Text -split "`n") {
            if ($line -match '^(ok   |WRONG) ([^(]+?)(?: \((.*)\))?$') {
                $found++
                $row = "${program}: $($Matches[2])"
                if (-not $checks.Contains($row)) { $checks[$row] = [ordered]@{ WSL2 = '-'; DSL = '-' } }
                $checks[$row][$name] = $Matches[1].Trim()
                if ($Matches[1] -eq 'WRONG') { $wrong += "$name, ${row}: $($Matches[3])" }
            } elseif ($line -match '^time  (.+): ([\d.]+) us$') {
                $row = "${program}: $($Matches[1])"
                if (-not $times.Contains($row)) { $times[$row] = [ordered]@{ WSL2 = $null; DSL = $null } }
                $times[$row][$name] = [double]::Parse($Matches[2], [cultureinfo]::InvariantCulture)
            }
        }
        # A program that ends itself, or that has no lines of its own, is a check too.
        $row = "${program}: it ends well"
        if (-not $checks.Contains($row)) { $checks[$row] = [ordered]@{ WSL2 = '-'; DSL = '-' } }
        $checks[$row][$name] = if ($said.Code -eq 0) { 'ok' } else { 'WRONG' }
        if ($said.Code -ne 0 -and -not ($said.Text -match '(?m)^WRONG ')) {
            $last = @($said.Text -split "`n" | Where-Object { $_ }) | Select-Object -Last 6
            $wrong += "$name, ${program} ended with $($said.Code) after $found checks: $($last -join ' | ')"
        }
    }
}

# --- 4. The training.
$training = $null
if ($Runs -gt 0) {
    $output = Join-Path $place 'training.json'
    $data = Join-Path $place 'training'
    $null = New-Item -ItemType Directory -Force -Path $data
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'training.py') -Destination $data -Force
    # In the same surroundings, from the folder of the data.
    $command = ($surroundings -split "`r?`n" | Where-Object { $_ -notmatch '^cd ' }) -join "`n"
    $command += "`n$uv --with torch==2.16.0 --with numpy python training.py --data data"
    & (Join-Path $PSScriptRoot 'training-time.ps1') -WslDistribution $WslDistribution -Folder $data `
        -Output $output -Command $command -Runs $Runs -Dsl $Dsl
    if ($LASTEXITCODE -ne 2 -and (Test-Path -LiteralPath $output)) {
        $training = Get-Content -Raw -LiteralPath $output | ConvertFrom-Json
    }
}

[ordered]@{
    date = (Get-Date).ToString('o'); gpu = $gpu; commit = git -C $PSScriptRoot rev-parse HEAD
    checks = $checks; times_us = $times; wrong = $wrong; programs = $ended; training = $training
} | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $place 'results.json') -Encoding utf8

$checks.GetEnumerator() | ForEach-Object {
    [pscustomobject]@{ Check = $_.Key; WSL1 = 'no CUDA'; WSL2 = $_.Value.WSL2; DSL = $_.Value.DSL }
} | Format-Table -AutoSize | Out-String -Width 200 | Write-Host
$wrong | ForEach-Object { Write-Host "WRONG on $_" }
$times.GetEnumerator() | ForEach-Object {
    $two = $_.Value.WSL2; $ours = $_.Value.DSL
    [pscustomobject]@{
        'Time in us' = $_.Key; WSL1 = 'no CUDA'
        WSL2 = if ($null -ne $two) { '{0:n1}' -f $two } else { '-' }
        DSL = if ($null -ne $ours) { '{0:n1}' -f $ours } else { '-' }
        'DSL against WSL2' = if ($two -and $ours) { '{0:n2}' -f ($ours / $two) } else { '-' }
    }
} | Format-Table -AutoSize | Out-String -Width 200 | Write-Host
if ($training) {
    Write-Host ('training: WSL2 {0:n3} s, DSL {1:n3} s, {2:n2} times as long' -f
        [double]$training.median.WSL2, [double]$training.median.DSL, [double]$training.dsl_to_wsl2)
} else {
    Write-Host 'training: not timed'
}
Write-Host "written to $(Join-Path $place 'results.json')"
$good = -not @($checks.Values | Where-Object { $_.DSL -ne 'ok' }).Count
exit [int](-not ($good -and ($Runs -le 0 -or ($training -and $training.dsl_to_wsl2 -le 1))))
