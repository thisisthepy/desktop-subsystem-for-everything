# Puts the settings app of Windows into a folder with a stand-in for dsl, to look at it without DSL and
# without anything of this computer changing: what is pressed there only changes the stand-in's own file.
#
#   powershell sample.ps1 <folder with DsxSettings.exe> <new folder> [-Empty]
#
# With -Empty no system is installed yet, as after a first installation. Then start
# <new folder>\settings\DsxSettings.exe; `--lang en` shows it in another language than the user's.
param([Parameter(Mandatory)][string]$App, [Parameter(Mandatory)][string]$Folder, [switch]$Empty)
$ErrorActionPreference = 'Stop'

if (Test-Path $Folder) { throw "$Folder is there already" }
$Folder = (New-Item -ItemType Directory $Folder).FullName
Copy-Item -Recurse $App (Join-Path $Folder 'settings')
Copy-Item (Join-Path $PSScriptRoot $(if ($Empty) { 'none.json' } else { 'two.json' })) (Join-Path $Folder 'state.json')
Add-Type -OutputType ConsoleApplication -OutputAssembly (Join-Path $Folder 'dsl.exe') `
    -ReferencedAssemblies System.Web.Extensions, System.Core -Path (Join-Path $PSScriptRoot 'StandIn.cs')
