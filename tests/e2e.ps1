#Requires -Version 7.0
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$relayDirectory = Join-Path $root 'relay'
$wrangler = Join-Path $relayDirectory 'node_modules/wrangler/bin/wrangler.js'
if (-not (Test-Path -LiteralPath $wrangler -PathType Leaf)) {
    throw 'Install the relay dependencies with npm --prefix relay ci.'
}
$node = (Get-Command 'node.exe').Source
$cargo = Get-Command 'cargo.exe' -ErrorAction SilentlyContinue
$cargoPath = if ($cargo) { $cargo.Source } else { Join-Path $env:USERPROFILE '.cargo/bin/cargo.exe' }
if (-not (Test-Path -LiteralPath $cargoPath -PathType Leaf)) {
    throw 'Cargo was not found. Install the Rust MSVC toolchain.'
}

$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$listener.Start()
try {
    $port = $listener.LocalEndpoint.Port
} finally {
    $listener.Stop()
}

$start = [Diagnostics.ProcessStartInfo]::new($node)
$start.WorkingDirectory = $relayDirectory
$start.CreateNoWindow = $true
$start.UseShellExecute = $false
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
foreach ($argument in @($wrangler, 'dev', '--local', '--ip', '127.0.0.1', '--port', "$port", '--inspector-port', '0')) {
    $start.ArgumentList.Add($argument)
}

$relay = [Diagnostics.Process]::Start($start)
$stdout = $relay.StandardOutput.ReadToEndAsync()
$stderr = $relay.StandardError.ReadToEndAsync()
$previousRelay = $env:AGENTDESK_E2E_RELAY
$failure = $null
try {
    $ready = $false
    $deadline = [DateTime]::UtcNow.AddSeconds(60)
    $health = "http://127.0.0.1:$port/"
    while ([DateTime]::UtcNow -lt $deadline -and -not $relay.HasExited) {
        try {
            $response = Invoke-WebRequest -Method Head -Uri $health -TimeoutSec 2
            if ([int]$response.StatusCode -eq 204) {
                $ready = $true
                break
            }
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }
    if (-not $ready) {
        throw 'The local relay did not answer its health check.'
    }
    $env:AGENTDESK_E2E_RELAY = "ws://127.0.0.1:$port"
    & $cargoPath test --manifest-path (Join-Path $root 'Cargo.toml') --locked -p agentdesk-client -p host --test e2e --test emergency -- --ignored --test-threads=1
    if ($LASTEXITCODE -ne 0) {
        throw "AgentDesk end-to-end test failed with exit code $LASTEXITCODE."
    }
} catch {
    $failure = $_
} finally {
    $env:AGENTDESK_E2E_RELAY = $previousRelay
    if (-not $relay.HasExited) {
        $relay.Kill($true)
    }
    $relay.WaitForExit()
    $relay.Dispose()
}

if ($failure) {
    Write-Host ($stdout.GetAwaiter().GetResult())
    Write-Host ($stderr.GetAwaiter().GetResult())
    throw $failure
}
