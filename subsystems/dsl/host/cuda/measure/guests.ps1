# What the measurements have in common: running a text in a system, and saying it things.

# Runs `Text` in the bash of a system: what it wrote, and how it ended.
function Invoke-Guest([string[]]$System, [string]$Text) {
    $start = [System.Diagnostics.ProcessStartInfo]::new($System[0])
    foreach ($word in @($System | Select-Object -Skip 1) + 'bash', '-l', '-s') { $start.ArgumentList.Add($word) }
    $utf8 = [System.Text.UTF8Encoding]::new($false)
    $start.UseShellExecute = $false
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.StandardInputEncoding = $utf8
    $start.StandardOutputEncoding = $utf8
    $process = [System.Diagnostics.Process]::Start($start)
    $written = $process.StandardOutput.ReadToEndAsync()
    $process.StandardInput.Write(($Text -replace "`r", '') + "`n")
    $process.StandardInput.Close()
    $process.WaitForExit()
    [pscustomobject]@{ Text = $written.Result -replace "`r", ''; Code = $process.ExitCode }
}

function ConvertTo-Quoted([string]$Text) { "'" + $Text.Replace("'", "'\''") + "'" }

# How both systems see a folder of a Windows drive.
function ConvertTo-Seen([string]$Place) {
    if ($Place -notmatch '^([A-Za-z]):\\') { throw "$Place is not on a drive that both systems see" }
    '/mnt/' + $Matches[1].ToLowerInvariant() + '/' + ($Place.Substring(3) -replace '\\', '/')
}
