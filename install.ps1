$ErrorActionPreference = 'Stop'

$Repo = 'Faelayis/t3code-jcode-acp'
$Version = if ($env:T3CODE_JCODE_ACP_VERSION) { $env:T3CODE_JCODE_ACP_VERSION } else { 'latest' }

if ($Version -eq 'latest') {
  $InstallerUrl = "https://github.com/$Repo/releases/latest/download/t3code-jcode-acp-installer.ps1"
} else {
  $Tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
  $InstallerUrl = "https://github.com/$Repo/releases/download/$Tag/t3code-jcode-acp-installer.ps1"
}

try {
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
  # Ignore when TLS 1.2+ is managed by the OS runtime
}

$TmpInstaller = Join-Path ([System.IO.Path]::GetTempPath()) ("t3code-jcode-acp-installer-" + [System.Guid]::NewGuid().ToString('N') + ".ps1")
try {
  Invoke-RestMethod -Uri $InstallerUrl -OutFile $TmpInstaller
  $ShellExe = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'powershell.exe' }
  & $ShellExe -NoProfile -ExecutionPolicy Bypass -File $TmpInstaller
  if ($LASTEXITCODE -ne 0) {
    throw "t3code-jcode-acp installer failed with exit code $LASTEXITCODE"
  }
} finally {
  Remove-Item -LiteralPath $TmpInstaller -Force -ErrorAction SilentlyContinue
}

Write-Host ""
Write-Host "Next step: run 't3code-jcode-acp install' to configure T3 Code and J-Code MCP."
