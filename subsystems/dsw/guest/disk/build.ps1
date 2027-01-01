# Builds the driver of the guest's system disk, dswdisk.sys, as guest/driver.ps1 says:
#
#   pwsh subsystems/dsw/guest/disk/build.ps1 -Out <folder>
param(
    [Parameter(Mandatory)] [string] $Out,
    # The version of the kit, when it is not to be the newest that is there.
    [string] $Kit
)
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\..\driver.ps1" -Source $PSScriptRoot -Name dswdisk -Code disk -Library storport.lib -Out $Out -Kit $Kit `
    -Defines '/DNTDDI_VERSION=0x0A000000'
