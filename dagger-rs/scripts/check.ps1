#requires -Version 5.1

<#
.SYNOPSIS
Runs DaggerPort runtime and launcher checks without launching the game.
.PARAMETER Scope
Runtime runs the Rust crate and binary unit tests. Launcher compiles the C# WPF launcher. Full (default) runs both.
.EXAMPLE
.\scripts\check.ps1 -Scope Runtime
.EXAMPLE
.\scripts\check.ps1 -Scope Launcher
#>
[CmdletBinding()]
param(
    [ValidateSet('Runtime', 'Launcher', 'Full')]
    [string]$Scope = 'Full'
)

$ErrorActionPreference = 'Stop'

function Invoke-Check([string]$Program, [string[]]$Arguments) {
    Write-Host "[$PWD] $Program $($Arguments -join ' ')"
    $ErrorActionPreference = 'Continue'
    $global:LASTEXITCODE = $null
    & $Program @Arguments
    if ($null -eq $global:LASTEXITCODE) { throw "Could not run $Program." }
    if ($global:LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') failed with exit code $global:LASTEXITCODE."
    }
}

$rsRoot = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$repoRoot = (Get-Item -LiteralPath (Join-Path $rsRoot '..')).FullName
$cargo = (Get-Command cargo -CommandType Application | Select-Object -First 1).Source

Push-Location -LiteralPath $rsRoot
try {
    if ($Scope -ne 'Launcher') {
        Invoke-Check $cargo @('test', '--locked', '--lib', '-p', 'dagger-gpu', '-p', 'dagger-shader', '-p', 'dagger-hle', '-p', 'dagger-game')
        Invoke-Check $cargo @('test', '--locked', '--bin', 'dagger')
    }

    if ($Scope -ne 'Runtime') {
        $buildCmd = Join-Path $repoRoot 'launcher\build.cmd'
        if (-not (Test-Path -LiteralPath $buildCmd)) {
            throw "Launcher build script not found at $buildCmd."
        }
        Invoke-Check 'cmd.exe' @('/c', $buildCmd)
    }
} finally {
    Pop-Location
}
Write-Host "$Scope checks passed."
