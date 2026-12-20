# Builds the Windows release binary, generates its SHA-256 file in the format
# src/update.rs verifies, and idempotently publishes both to Forgejo Releases.
# Uses local FORGEJO_TOKEN when set; otherwise stages over scp + ssh to dev,
# sourcing ~/.config/.secrets on dev and cleaning up remote temp files on exit.
param(
  [string]$Tag = '',
  [string]$RepoUrl = 'https://git.sis.jp',
  [string]$OwnerRepo = 'miyabisun/bluearchive-aoi',
  [string]$RemoteHost = 'dev',
  [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$baseUrl = $RepoUrl.Trim().TrimEnd('/')
$assetName = 'bluearchive-aoi-x86_64-pc-windows-msvc.exe'
$shaName = "$assetName.sha256"

$manifest = [IO.File]::ReadAllText((Join-Path $root 'Cargo.toml'))
$match = [regex]::Match($manifest, '\[package\]\r?\nname = "bluearchive-aoi"\r?\nversion = "([0-9.]+)"')
if (-not $match.Success) { throw 'Cargo.toml names no version of bluearchive-aoi' }
$pkgVersion = $match.Groups[1].Value
if ([string]::IsNullOrWhiteSpace($Tag)) {
  $Tag = "v$pkgVersion"
}
if ($Tag -ne "v$pkgVersion") {
  throw "Tag ($Tag) does not match Cargo.toml version (v$pkgVersion)"
}

if (-not $SkipBuild) {
  Push-Location $root
  try {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release --locked failed ($LASTEXITCODE)" }
  } finally {
    Pop-Location
  }
}

$builtExe = Join-Path $root 'target\release\bluearchive-aoi.exe'
if (-not (Test-Path -LiteralPath $builtExe)) {
  throw "Built executable not found: $builtExe"
}

$stageId = [Guid]::NewGuid().ToString('N')
$stageDir = Join-Path ([IO.Path]::GetTempPath()) "bluearchive-aoi-release-$stageId"
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

$remoteDir = "/tmp/bluearchive-aoi-release-$stageId"
$remoteCreated = $false

try {
  $exeAsset = Join-Path $stageDir $assetName
  $shaAsset = Join-Path $stageDir $shaName
  Copy-Item -LiteralPath $builtExe -Destination $exeAsset -Force

  $hash = (Get-FileHash -LiteralPath $exeAsset -Algorithm SHA256).Hash.ToLowerInvariant()
  $utf8NoBom = New-Object Text.UTF8Encoding $false
  [IO.File]::WriteAllText($shaAsset, "$hash  $assetName`n", $utf8NoBom)

  $apiBase = "$baseUrl/api/v1/repos/$OwnerRepo/releases"

  if (-not [string]::IsNullOrWhiteSpace($env:FORGEJO_TOKEN)) {
    # Pass auth header via curl config on stdin so the token is never in argv or stdout.
    $curlAuth = "header = `"Authorization: token $($env:FORGEJO_TOKEN)`"`n"

    $getResp = $curlAuth | & curl.exe -sS -K - -w "`n%{http_code}" "$apiBase/tags/$Tag"
    if ($LASTEXITCODE -ne 0) { throw "Failed to query Forgejo release $Tag" }
    $lines = @($getResp -split "`r?`n")
    $statusCode = $lines[-1]
    $bodyText = ($lines[0..($lines.Count - 2)] -join "`n")

    if ($statusCode -eq '200') {
      $release = $bodyText | ConvertFrom-Json
    } elseif ($statusCode -eq '404') {
      $payload = @{
        tag_name = $Tag
        name = $Tag
        draft = $false
        prerelease = $false
      } | ConvertTo-Json -Compress
      $payloadFile = Join-Path $stageDir 'release.json'
      [IO.File]::WriteAllText($payloadFile, $payload, $utf8NoBom)
      $createResp = $curlAuth | & curl.exe -fsS -K - -X POST -H 'Content-Type: application/json' --data-binary "@$payloadFile" $apiBase
      if ($LASTEXITCODE -ne 0) { throw "Failed to create Forgejo release $Tag" }
      $release = $createResp | ConvertFrom-Json
    } else {
      throw "Unexpected HTTP $statusCode querying Forgejo release $Tag"
    }

    $releaseId = $release.id
    $assetsResp = $curlAuth | & curl.exe -fsS -K - "$apiBase/$releaseId/assets"
    if ($LASTEXITCODE -ne 0) { throw "Failed to list release assets for $Tag" }
    $existingAssets = @($assetsResp | ConvertFrom-Json)

    foreach ($item in @(
      @{ Name = $assetName; Path = $exeAsset },
      @{ Name = $shaName; Path = $shaAsset }
    )) {
      foreach ($existing in $existingAssets) {
        if ($existing.name -eq $item.Name) {
          $null = $curlAuth | & curl.exe -fsS -K - -X DELETE "$apiBase/$releaseId/assets/$($existing.id)"
          if ($LASTEXITCODE -ne 0) { throw "Failed to delete existing asset $($item.Name)" }
        }
      }
      $uploadUrl = "$apiBase/$releaseId/assets?name=$([Uri]::EscapeDataString($item.Name))"
      $null = $curlAuth | & curl.exe -fsS -K - -X POST -F "attachment=@$($item.Path)" $uploadUrl
      if ($LASTEXITCODE -ne 0) { throw "Failed to upload asset $($item.Name)" }
    }

    Write-Output "Published $Tag to $($release.html_url)"
    Write-Output "SHA-256 ($assetName): $hash"
  } else {
    & ssh -o BatchMode=yes $RemoteHost "mkdir -p '$remoteDir'"
    if ($LASTEXITCODE -ne 0) { throw "Failed to create remote staging dir on $RemoteHost" }
    $remoteCreated = $true

    & scp -q -o BatchMode=yes $exeAsset $shaAsset "${RemoteHost}:${remoteDir}/"
    if ($LASTEXITCODE -ne 0) { throw "Failed to upload release assets to $RemoteHost" }

    $remoteScript = @'
set -euo pipefail
set +x
TAG="$1"
BASE_URL="$2"
OWNER_REPO="$3"
REMOTE_DIR="$4"
ASSET_NAME="$5"
SHA_NAME="${ASSET_NAME}.sha256"

cleanup() {
  rm -rf "$REMOTE_DIR"
}
trap cleanup EXIT

# shellcheck disable=SC1090
source "$HOME/.config/.secrets"
if [ -z "${FORGEJO_TOKEN:-}" ]; then
  echo "FORGEJO_TOKEN is not set in ~/.config/.secrets" >&2
  exit 1
fi

API_BASE="${BASE_URL}/api/v1/repos/${OWNER_REPO}/releases"
AUTH_CFG="${REMOTE_DIR}/.curl-auth"
umask 077
printf 'header = "Authorization: token %s"\n' "$FORGEJO_TOKEN" > "$AUTH_CFG"

RESP_FILE="${REMOTE_DIR}/resp.json"
HTTP_CODE="$(curl -sS -K "$AUTH_CFG" -o "$RESP_FILE" -w '%{http_code}' "${API_BASE}/tags/${TAG}")"
if [ "$HTTP_CODE" = "404" ]; then
  PAYLOAD="$(jq -nc --arg tag "$TAG" '{tag_name: $tag, name: $tag, draft: false, prerelease: false}')"
  curl -fsS -K "$AUTH_CFG" -X POST -H 'Content-Type: application/json' -d "$PAYLOAD" -o "$RESP_FILE" "$API_BASE"
elif [ "$HTTP_CODE" != "200" ]; then
  echo "Unexpected HTTP ${HTTP_CODE} querying release ${TAG}" >&2
  exit 1
fi

RELEASE_ID="$(jq -r '.id' "$RESP_FILE")"
HTML_URL="$(jq -r '.html_url' "$RESP_FILE")"
ASSETS_FILE="${REMOTE_DIR}/assets.json"
curl -fsS -K "$AUTH_CFG" -o "$ASSETS_FILE" "${API_BASE}/${RELEASE_ID}/assets"

for NAME in "$ASSET_NAME" "$SHA_NAME"; do
  EXISTING_IDS="$(jq -r --arg name "$NAME" '.[] | select(.name == $name) | .id' "$ASSETS_FILE")"
  for AID in $EXISTING_IDS; do
    curl -fsS -K "$AUTH_CFG" -X DELETE "${API_BASE}/${RELEASE_ID}/assets/${AID}" >/dev/null
  done
  curl -fsS -K "$AUTH_CFG" -X POST -F "attachment=@${REMOTE_DIR}/${NAME}" \
    "${API_BASE}/${RELEASE_ID}/assets?name=${NAME}" >/dev/null
done

echo "Published ${TAG} to ${HTML_URL}"
'@
    $remoteScriptLf = $remoteScript -replace "`r`n", "`n"
    $remoteScriptLf | & ssh -o BatchMode=yes $RemoteHost "bash -s -- '$Tag' '$baseUrl' '$OwnerRepo' '$remoteDir' '$assetName'"
    if ($LASTEXITCODE -ne 0) { throw "Remote Forgejo release publish failed ($LASTEXITCODE)" }
    $remoteCreated = $false
    Write-Output "SHA-256 ($assetName): $hash"
  }
} finally {
  if ($remoteCreated) {
    & ssh -o BatchMode=yes $RemoteHost "rm -rf '$remoteDir'" 2>$null
  }
  Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
}
