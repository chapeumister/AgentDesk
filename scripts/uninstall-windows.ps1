#Requires -Version 7.0
[CmdletBinding(SupportsShouldProcess)]
param()

$ErrorActionPreference = 'Stop'
$directory = (Resolve-Path -LiteralPath $PSScriptRoot).ProviderPath
$marker = Join-Path $directory '.agentdesk-install.json'
$installation = Get-Content -LiteralPath $marker -Raw -Encoding UTF8 | ConvertFrom-Json
if ($installation.product -cne 'AgentDesk' -or $installation.destination -ine $directory -or $installation.installer -ne 1) {
    throw 'This directory was not registered by the AgentDesk installer.'
}

if ($PSCmdlet.ShouldProcess($directory, 'Remove installed AgentDesk files')) {
    $files = @(
        'AgentDesk.exe', 'agentdesk-host.exe', 'agentdesk-client.exe', 'agentdesk-relay.txt',
        'LICENSE', 'NOTICE', 'README.md',
        'Install-AgentDesk.ps1', 'Uninstall-AgentDesk.ps1', 'BUILD.json', 'SHA256SUMS',
        '.agentdesk-install.json'
    )
    foreach ($name in $files) {
        $path = Join-Path $directory $name
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            Remove-Item -LiteralPath $path
        }
    }
    if (-not (Get-ChildItem -LiteralPath $directory -Force | Select-Object -First 1)) {
        [IO.Directory]::Delete($directory, $false)
    }
}
