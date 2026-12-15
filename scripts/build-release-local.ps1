#!/usr/bin/env pwsh
<#
.SYNOPSIS
  Build Dias Desktop for Windows locally and publish the GitHub release.
  Fallback when GitHub Actions minutes/quota are exhausted.

.DESCRIPTION
  Mirrors .github/workflows/desktop.yml (windows_only mode):
    1. Checks prerequisites (git, node 22, rust, gh)
    2. Pulls latest main
    3. npm install + tauri build (MSI)
    4. Generates latest.json (windows-only) + SHA256SUMS.txt
    5. Creates/updates the vX.Y.Z release and uploads assets
    6. Refreshes the floating desktop-latest release (updater endpoint)

  Set $env:TAURI_SIGNING_PRIVATE_KEY before running to keep auto-update
  working. Without it the MSI is still installable, but latest.json is
  skipped and existing auto-update manifests are left untouched.

.PARAMETER Version
  Release version without the 'v' prefix. Default: 0.13.9

.PARAMETER RepoDir
  Directory to clone/update the repo in. Default: $HOME\dias-local-build

.EXAMPLE
  $env:TAURI_SIGNING_PRIVATE_KEY = Get-Content .\tauri.key -Raw
  .\build-release-local.ps1 -Version 0.13.9
#>
param(
  [string]$Version = "0.13.9",
  [string]$RepoDir = (Join-Path $HOME "dias-local-build")
)

$ErrorActionPreference = "Stop"

function Step($msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }
function Ok($msg)   { Write-Host "OK: $msg" -ForegroundColor Green }
function Warn($msg) { Write-Host "WARN: $msg" -ForegroundColor Yellow }
function Die($msg)  { Write-Host "ERROR: $msg" -ForegroundColor Red; exit 1 }

if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+') { Die "Version '$Version' does not look like X.Y.Z" }
$Tag = "v$Version"

# ---------------------------------------------------------------- prerequisites
Step "Checking prerequisites"

function Need($cmd, $hint) {
  if (-not (Get-Command $cmd -ErrorAction SilentlyContinue)) { Die "Missing '$cmd'. $hint" }
  Ok "$cmd found"
}

Need git "Install Git for Windows: winget install Git.Git"
Need node "Install Node 22: winget install OpenJS.NodeJS.LTS"
Need cargo "Install Rust: winget install Rustlang.Rustup  (then restart the shell)"
Need gh "Install GitHub CLI: winget install GitHub.cli"

$nodeMajor = (node -v) -replace '^v(\d+)\..*', '$1'
if ([int]$nodeMajor -lt 20) { Die "Node $nodeMajor too old, need 20+ (22 recommended)" }

# MSVC linker is required for the x86_64-pc-windows-msvc target.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$hasLinker = (Get-Command link.exe -ErrorAction SilentlyContinue) -or `
             ($vswhere -and (Test-Path $vswhere) -and (& $vswhere -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath))
if (-not $hasLinker) {
  Die ("MSVC C++ build tools not found. Install 'Visual Studio Build Tools 2022' " +
       "with the 'Desktop development with C++' workload, then re-run.")
}
Ok "MSVC build tools found"

gh auth status 2>$null | Out-Null
if ($LASTEXITCODE -ne 0) { Die "gh is not authenticated. Run: gh auth login" }
Ok "gh authenticated"

$haveSigningKey = -not [string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY)
if ($haveSigningKey) { Ok "TAURI_SIGNING_PRIVATE_KEY is set (auto-update will work)" }
else { Warn "TAURI_SIGNING_PRIVATE_KEY not set: MSI will be unsigned and latest.json will be skipped (manual install only)" }

# ---------------------------------------------------------------- source
Step "Updating source in $RepoDir"
if (Test-Path (Join-Path $RepoDir ".git")) {
  git -C $RepoDir fetch origin --tags
  git -C $RepoDir checkout main
  git -C $RepoDir pull --ff-only origin main
} else {
  git clone --depth 1 --branch main https://github.com/TheOwlOps/Dias.git $RepoDir
}
$sha = (git -C $RepoDir rev-parse --short HEAD).Trim()
Ok "main at $sha"

# ---------------------------------------------------------------- build
Step "Building Dias Desktop (this takes ~20-30 min on first run)"
Push-Location (Join-Path $RepoDir "dias-desktop")
try {
  rustup target add x86_64-pc-windows-msvc
  npm install --no-audit --no-fund
  npx tauri build --target x86_64-pc-windows-msvc --bundles msi
} finally { Pop-Location }

$bundleDir = Join-Path $RepoDir "dias-desktop\target\x86_64-pc-windows-msvc\release\bundle\msi"
$msi = Get-ChildItem $bundleDir -Filter "Dias_*.msi" | Select-Object -First 1
if (-not $msi) { Die "No MSI found in $bundleDir" }
Ok "Built $($msi.Name) ($([math]::Round($msi.Length / 1MB, 1)) MiB)"

$sigFile = "$($msi.FullName).sig"
$msiSig = ""
if (Test-Path $sigFile) { $msiSig = (Get-Content $sigFile -Raw).Trim(); Ok "Updater signature present" }
elseif ($haveSigningKey) { Warn ".sig not written by tauri build; signing explicitly"
  Push-Location (Join-Path $RepoDir "dias-desktop")
  try { npx --yes @tauri-apps/cli@2 signer sign --app-version $Version $msi.FullName } finally { Pop-Location }
  if (Test-Path $sigFile) { $msiSig = (Get-Content $sigFile -Raw).Trim(); Ok "Updater signature created" }
}

# ---------------------------------------------------------------- stage assets
Step "Staging release assets"
$flat = Join-Path $RepoDir "dist-flat"
if (Test-Path $flat) { Remove-Item $flat -Recurse -Force }
New-Item -ItemType Directory $flat | Out-Null
Copy-Item $msi.FullName $flat
if ($msiSig) { Copy-Item $sigFile $flat }

# SHA256SUMS.txt
Get-ChildItem $flat -File | Where-Object { $_.Name -ne "SHA256SUMS.txt" } | ForEach-Object {
  $h = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
  "$h  $($_.Name)"
} | Set-Content (Join-Path $flat "SHA256SUMS.txt")
Ok "SHA256SUMS.txt written"

# latest.json (windows-only), mirroring scripts/generate-latest-json.sh
$latestJson = $null
if ($msiSig) {
  $notes = ""
  try { $notes = (gh release view $Tag --json body -q .body 2>$null) } catch { $notes = "" }
  $latest = [ordered]@{
    version   = $Version
    notes     = $notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = [ordered]@{
      "windows-x86_64" = [ordered]@{
        signature = $msiSig
        url       = "https://github.com/TheOwlOps/Dias/releases/download/$Tag/$($msi.Name)"
      }
    }
  }
  $latestJson = Join-Path $flat "latest.json"
  # Write UTF-8 without BOM: some JSON parsers choke on a BOM.
  [System.IO.File]::WriteAllText($latestJson,
    ($latest | ConvertTo-Json -Depth 5),
    [System.Text.UTF8Encoding]::new($false))
  Ok "latest.json written (windows-only)"
} else {
  Warn "Skipping latest.json (no signature); updater endpoint left untouched"
}

# ---------------------------------------------------------------- publish
Step "Publishing GitHub release $Tag"
$ghOut = gh release view $Tag --json tagName -q .tagName 2>$null
$releaseExists = ($LASTEXITCODE -eq 0)
if (-not $releaseExists) {
  gh release create $Tag --title "Dias Desktop v$Version" --target $sha --generate-notes
  Ok "Release $Tag created"
} else {
  Ok "Release $Tag exists; assets will be overwritten (--clobber)"
}
$assets = Get-ChildItem $flat -File | ForEach-Object { $_.FullName }
gh release upload $Tag $assets --clobber
Ok "Uploaded $($assets.Count) assets to $Tag"

if ($latestJson) {
  Step "Refreshing floating desktop-latest release (updater endpoint)"
  Push-Location $RepoDir
  try {
    git tag -f desktop-latest | Out-Null
    git push -f origin desktop-latest
    gh release view desktop-latest --json tagName -q .tagName 2>$null | Out-Null
    $floatExists = ($LASTEXITCODE -eq 0)
    if ($floatExists) { gh release upload desktop-latest $latestJson --clobber }
    else { gh release create desktop-latest --title "Dias Desktop (latest)" --notes "Floating release hosting latest.json for the Tauri updater." $latestJson }
    Ok "desktop-latest/latest.json refreshed"
  } finally { Pop-Location }
}

Write-Host "`nDone. Download: https://github.com/TheOwlOps/Dias/releases/tag/$Tag" -ForegroundColor Green
