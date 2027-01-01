# Builds the driver of the guest's keyboard and mouse, dswinput.sys, as guest/driver.ps1 says:
#
#   pwsh subsystems/dsw/guest/input/build.ps1 -Out <folder>
param(
    [Parameter(Mandatory)] [string] $Out,
    # The version of the kit, when it is not to be the newest that is there.
    [string] $Kit
)
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\..\driver.ps1" -Source $PSScriptRoot -Name dswinput -Code input -Library hidclass.lib -Out $Out -Kit $Kit `
    -Defines '/DNTDDI_VERSION=0x0A000008'
