# Installs a distribution of DSL's list, or of a .wsl file, on this Windows computer and tries it: its
# publisher's first user, a package of its own package manager, a service, and that all of it is there after
# it was shut down. It is the test two::l_fr26_... of the crate dsl-host-core, for one distribution after
# another:
#
#   pwsh try-distribution.ps1 -Programs <folder> [-Distribution debian-13, fedora-45] [-File <file.wsl>]
#
# -Programs is a folder with DSL's programs of this tree, its kernel (vmlinux) and the guest's first files
# (dsl-first-files.cpio), as an installation has them. -File is given to `dsl install --from-file` in place
# of the list.
#
# Everything is in a folder of its own (-State), and is deleted after each one unless -Keep is given. The
# computer's own distributions are neither read nor changed. DSL's container is one for each user, though:
# this stops when a DSL runs that is not of the folder, unless -Beside is given.
param(
    [Parameter(Mandatory)][string]$Programs,
    [string[]]$Distribution = @('debian-13', 'fedora-45'),
    [string]$File,
    [string]$State = (Join-Path ([IO.Path]::GetPathRoot($PSScriptRoot)) "dsl-try-$PID"),
    [int]$Minutes = 30,
    [switch]$Keep, [switch]$Beside
)
$ErrorActionPreference = 'Stop'
$Programs = (Resolve-Path -LiteralPath $Programs).Path
foreach ($name in 'dsl.exe', 'dsl-hostd.exe', 'dsl-kernel.exe', 'dsl-process.exe', 'vmlinux', 'dsl-first-files.cpio') {
    if (-not (Test-Path -LiteralPath (Join-Path $Programs $name))) { throw "$Programs has no $name" }
}
$running = @(Get-CimInstance Win32_Process | Where-Object {
        $_.Name -eq 'dsl-kernel.exe' -and -not "$($_.ExecutablePath)".StartsWith("$Programs\", 'OrdinalIgnoreCase')
    })
if ($running -and -not $Beside) {
    throw "another DSL runs ($($running[0].ExecutablePath)); shut it down with dsl stop --all, or give -Beside"
}
if (Test-Path -LiteralPath $State) { throw "$State is there already" }
if ($File) { $File = (Resolve-Path -LiteralPath $File).Path; $Distribution = @('from-file') }

$workspace = Join-Path $PSScriptRoot '../../../subsystems/dsl'
$test = 'two::l_fr26_a_publishers_distribution_has_its_first_user_packages_and_services'
$kept = @{}
foreach ($name in 'PROGRAMS', 'STATE', 'PUBLISHED', 'FILE') { $kept[$name] = [Environment]::GetEnvironmentVariable("DSL_TEST_$name") }
$failed = @()
Push-Location $workspace
try {
    & cargo test -p dsl-host-core --test boot --no-run
    if ($LASTEXITCODE) { throw 'the test was not built' }
    foreach ($id in $Distribution) {
        New-Item -ItemType Directory -Force $State | Out-Null
        $env:DSL_TEST_PROGRAMS = $Programs
        $env:DSL_TEST_STATE = $State
        $env:DSL_TEST_PUBLISHED = $id
        $env:DSL_TEST_FILE = $File
        $log = Join-Path $State 'test.log'
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $cargo = Start-Process cargo -PassThru -NoNewWindow -RedirectStandardOutput $log -RedirectStandardError "$log.errors" `
            -ArgumentList 'test', '-p', 'dsl-host-core', '--test', 'boot', '--', '--ignored', '--exact', '--nocapture', $test
        # Read now, or the code of its end is not known later.
        $null = $cargo.Handle
        $ended = $cargo.WaitForExit($Minutes * 60000)
        if (-not $ended) { & taskkill.exe /T /F /PID $cargo.Id | Out-Null }
        Get-Content -LiteralPath $log, "$log.errors" -ErrorAction SilentlyContinue
        $fine = $ended -and $cargo.ExitCode -eq 0
        if (-not $fine) { $failed += $id }
        '{0}: {1} after {2:n0} s' -f $id, $(if ($fine) { 'passed' } elseif ($ended) { 'FAILED' } else { 'CUT OFF' }), $watch.Elapsed.TotalSeconds
        # What was cut off may still run.
        & (Join-Path $Programs 'dsl.exe') --state (Join-Path $State 'published') stop --all --force 2>$null
        if ($Keep -or -not $fine) { "its state is in $State"; $State = "$State-next" }
        else { Remove-Item -LiteralPath $State -Recurse -Force }
    }
}
finally {
    Pop-Location
    foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable("DSL_TEST_$name", $kept[$name]) }
}
if ($failed) { throw "failed: $($failed -join ', ')" }
