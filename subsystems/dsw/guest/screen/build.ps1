# Builds the driver of the guest's screen, dswscreen.sys, as guest/driver.ps1 says:
#
#   pwsh subsystems/dsw/guest/screen/build.ps1 -Out <folder>
param(
    [Parameter(Mandatory)] [string] $Out,
    # The version of the kit, when it is not to be the newest that is there.
    [string] $Kit
)
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\..\driver.ps1" -Source $PSScriptRoot -Name dswscreen -Code screen -Library displib.lib -Out $Out -Kit $Kit `
    -Defines '/DNTDDI_VERSION=0x0A000008', '/DDXGKDDI_INTERFACE_VERSION=0x5023'
