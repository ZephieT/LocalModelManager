# Run only on a clean Windows CI runner. NSIS changes the current user's shortcuts and registry.
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_OS -ne 'Windows' -or $env:LMM_RUNNER -ne 'github-hosted') {
    throw 'This check needs a disposable GitHub-hosted Windows runner.'
}

$version = (Get-Content app/src-tauri/tauri.conf.json -Raw | ConvertFrom-Json).version
$setup = Resolve-Path "dist/Local.Model.Manager_${version}_x64-setup.exe"
$folder = Join-Path $env:RUNNER_TEMP 'LMM smoke'
$install = Join-Path $folder 'App'
$binary = Join-Path $install 'local-model-manager.exe'
$uninstall = Join-Path $install 'uninstall.exe'
$env:LMM_CONFIG_DIR = Join-Path $folder 'config'
$env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $folder 'webview'
New-Item -ItemType Directory $env:LMM_CONFIG_DIR | Out-Null

$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$listener.Start()
$port = $listener.LocalEndpoint.Port
$listener.Stop()
$base = "http://127.0.0.1:$port"
# Windows finds client databases through the user profile, whatever LMM_CONFIG_DIR says.
@("gateway_port = $port", 'probe_ports = []', "cindy_db = '$(Join-Path $env:LMM_CONFIG_DIR 'missing-cindy.db')'") |
    Set-Content (Join-Path $env:LMM_CONFIG_DIR 'config.toml') -Encoding ascii
# Simulate an upgrade from a version before device credentials existed.
$settings = Join-Path $env:LMM_CONFIG_DIR 'settings.json'
$sharing = Join-Path $env:LMM_CONFIG_DIR 'sharing.json'
'{"auto_load":false}' | Set-Content $settings -Encoding ascii
'{"enabled":false,"models":{}}' | Set-Content $sharing -Encoding ascii
$settingsHash = (Get-FileHash $settings).Hash
$sharingHash = (Get-FileHash $sharing).Hash

# NSIS requires /D to be the final argument, without quotes even for paths with spaces.
$installer = Start-Process $setup -ArgumentList '/S', "/D=$install" -Wait -PassThru
if ($installer.ExitCode -ne 0) { throw "Installer failed with $($installer.ExitCode)" }
try {
    # Tauri embeds the NSIS bundle type and restores the standalone marker after bundling.
    $expected = [IO.File]::ReadAllBytes((Resolve-Path dist/local-model-manager.exe).Path)
    $marker = '__TAURI_BUNDLE_TYPE_VAR_UNK'
    $offset = [Text.Encoding]::ASCII.GetString($expected).IndexOf($marker, [StringComparison]::Ordinal)
    if ($offset -lt 0) { throw 'Missing Tauri bundle type marker.' }
    [Text.Encoding]::ASCII.GetBytes('NSS').CopyTo($expected, $offset + $marker.Length - 3)
    $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($expected))
    if ((Get-FileHash $binary).Hash -ne $hash) {
        throw 'The installed executable differs from the build.'
    }
    # Model an installed desktop app without starting or probing a real server.
    $fixture = Join-Path $env:LOCALAPPDATA 'Programs\Ollama\ollama.exe'
    New-Item -ItemType Directory -Path (Split-Path $fixture) -Force | Out-Null
    New-Item -ItemType File -Path $fixture | Out-Null
    $cli = Join-Path $env:USERPROFILE '.lmstudio\bin\lms.exe'
    New-Item -ItemType Directory -Path (Split-Path $cli) -Force | Out-Null
    New-Item -ItemType File -Path $cli | Out-Null
    $app = Start-Process $binary -PassThru
    $deadline = (Get-Date).AddSeconds(45)
    do {
        if ($app.HasExited) { throw "App exited with $($app.ExitCode)" }
        try {
            $status = Invoke-RestMethod "$base/lmm/status" -TimeoutSec 3
            break
        } catch {
            if ((Get-Date) -gt $deadline) { throw }
            Start-Sleep -Milliseconds 400
        }
    } while ($true)
    if ($status.version -ne $version -or $status.config_dir -ne $env:LMM_CONFIG_DIR) {
        throw 'Unexpected gateway version or config directory.'
    }
    $found = $status.discovered | Where-Object id -eq 'ollama'
    if (!$found -or [IO.Path]::GetFullPath($found.path) -ne $fixture -or $found.base_url -ne 'http://127.0.0.1:11434/v1') {
        throw 'Installed Ollama discovery failed.'
    }
    $lm = $status.discovered | Where-Object id -eq 'lmstudio'
    if (!$lm -or !$lm.cli_only -or $lm.service_status -ne 'unchecked' -or [IO.Path]::GetFullPath($lm.path) -ne $cli) {
        throw 'LM Studio CLI was mistaken for a server or a desktop app.'
    }
    Write-Host "Verified CLI-only discovery without port probing."
    $state = Invoke-RestMethod "$base/lmm/sharing"
    if ($state.enabled -ne $false -or $state.devices.Count -ne 0) { throw 'Unexpected sharing after upgrade.' }
    if ($status.auto_load -ne $false -or $status.config_issues.Count -ne 0) { throw 'Legacy configuration not loaded.' }
    if ((Get-FileHash $settings).Hash -ne $settingsHash -or (Get-FileHash $sharing).Hash -ne $sharingHash) {
        throw 'Desktop startup changed existing configuration.'
    }
    $plugin = Invoke-RestMethod "$base/lmm/clients/opencode/export-plugin" -Method Post -ContentType 'application/json' -Body '{}'
    if ((Get-FileHash $plugin.path).Hash -ne (Get-FileHash 'dist/lmm-remote.js').Hash) {
        throw 'Exported OpenCode plugin differs from the packaged plugin.'
    }
    if ((Invoke-RestMethod "$base/lmm/memory").used_bytes -le 0) { throw 'No system memory reading.' }
    if ((Invoke-WebRequest "$base/").Content -notmatch 'js/main\.js') { throw 'Missing desktop UI.' }
    Write-Host "Installed $version and verified the local gateway, UI, memory and legacy settings."
} finally {
    if ($app -and !$app.HasExited) {
        $app.Kill()
        $app.WaitForExit()
    }
    $removal = Start-Process $uninstall -ArgumentList '/S' -Wait -PassThru
    if ($removal.ExitCode -ne 0 -or (Test-Path $binary)) { throw 'Uninstallation failed.' }
}
