# Builds the Windows install folder: the agent, the window, the Chat Agent, the tray helper and the app's web export, in one
# zip (docs/specs/one-install.md section 4b). Run on win-x64 in PowerShell. NOT YET RUN: there was no Windows machine to try it on.
#   scripts\windows-app.ps1 -App <the app's web export, app\dist> [-Environment production|staging]
param(
  [Parameter(Mandatory = $true)][string]$App,
  [string]$Environment = "production"
)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
if (-not (Test-Path (Join-Path $App "index.html"))) { throw "-App must be the app's web export (a folder with index.html), not '$App'" }

cargo run --release --bin bundle -- --target win-x64 --environment $Environment
if ($LASTEXITCODE -ne 0) { throw "bundle failed" }
cargo build --release --features window --bin retaskable-window --bin retaskable-chat-agent
if ($LASTEXITCODE -ne 0) { throw "build failed" }

$bundle = "dist\agent\$Environment-win-x64"
Copy-Item target\release\retaskable-window.exe, target\release\retaskable-chat-agent.exe $bundle
if (Test-Path "$bundle\app") { Remove-Item -Recurse -Force "$bundle\app" }
Copy-Item -Recurse $App "$bundle\app"

New-Item -ItemType Directory -Force dist\windows | Out-Null
$zip = "dist\windows\Retaskable-$Environment-win-x64.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path "$bundle\*" -DestinationPath $zip
Write-Host "Built $zip (unsigned, no installer, no start-with-Windows entry yet)"
