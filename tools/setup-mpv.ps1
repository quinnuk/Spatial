$ErrorActionPreference = 'Stop'
$workspaceRoot = Split-Path -Parent $PSScriptRoot
$downloadRoot = Join-Path $PSScriptRoot 'downloads'
$extractRoot = Join-Path $downloadRoot 'mpv'
$binaryRoot = Join-Path $workspaceRoot 'apps/desktop/src-tauri/binaries'
$archive = Join-Path $downloadRoot 'mpv.7z'
$url = 'https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/20261210/mpv-x86_64-20261210-git-afd386480c.7z'
$expectedHash = 'f91b579ecbbf620c7dcd4de100e5a79589fb5ea224e9d2e95c78c792d5eea63a'

function Get-RemoteFile {
    param([string]$Uri, [string]$OutFile)
    for ($attempt = 1; $attempt -le 4; $attempt++) {
        try {
            if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
            & curl.exe --fail --location --silent --show-error --ipv4 --http1.1 --retry 3 --retry-all-errors --retry-delay 3 --connect-timeout 20 --max-time 600 --output $OutFile $Uri
            if ($LASTEXITCODE -ne 0) { throw "curl exited with code $LASTEXITCODE" }
            if (-not (Test-Path -LiteralPath $OutFile) -or (Get-Item -LiteralPath $OutFile).Length -eq 0) { throw 'Downloaded file is empty.' }
            return
        } catch {
            if ($attempt -eq 4) { throw }
            Write-Warning "Download failed (attempt $attempt of 4): $($_.Exception.Message)"
            Start-Sleep -Seconds (3 * $attempt)
        }
    }
}

function Get-RemoteText {
    param([string]$Uri)
    for ($attempt = 1; $attempt -le 4; $attempt++) {
        try {
            $content = & curl.exe --fail --location --silent --show-error --ipv4 --http1.1 --retry 3 --retry-all-errors --retry-delay 3 --connect-timeout 20 --max-time 120 $Uri
            if ($LASTEXITCODE -ne 0) { throw "curl exited with code $LASTEXITCODE" }
            return ($content -join "`n")
        } catch {
            if ($attempt -eq 4) { throw }
            Write-Warning "Download failed (attempt $attempt of 4): $($_.Exception.Message)"
            Start-Sleep -Seconds (3 * $attempt)
        }
    }
}

New-Item -ItemType Directory -Force -Path $downloadRoot,$extractRoot,$binaryRoot | Out-Null
if (Test-Path -LiteralPath $archive) {
    $existingHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($existingHash -ne $expectedHash) { Remove-Item -LiteralPath $archive -Force }
}
if (-not (Test-Path -LiteralPath $archive)) { Get-RemoteFile -Uri $url -OutFile $archive }
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant() -ne $expectedHash) {
    throw 'Downloaded mpv archive does not match the pinned SHA-256 digest.'
}
tar -xf $archive -C $extractRoot
if ($LASTEXITCODE -ne 0) { throw 'Cannot extract mpv archive with Windows tar.' }
Copy-Item -LiteralPath (Join-Path $extractRoot 'mpv.exe') -Destination (Join-Path $binaryRoot 'mpv-x86_64-pc-windows-msvc.exe') -Force
$licensePath = Join-Path $extractRoot 'doc/Copyright.txt'
if (-not (Test-Path -LiteralPath $licensePath)) {
    $licenseText = Get-RemoteText -Uri 'https://raw.githubusercontent.com/mpv-player/mpv/afd386480c27e8556e9fdef503a9ca82ab754d4f/Copyright'
} else { $licenseText = Get-Content -LiteralPath $licensePath -Raw }
Set-Content -LiteralPath (Join-Path $binaryRoot 'mpv-license.txt') -Value $licenseText -Encoding utf8
foreach ($licenseName in @('GPL','LGPL')) {
    $fullLicense = Get-RemoteText -Uri "https://raw.githubusercontent.com/mpv-player/mpv/afd386480c27e8556e9fdef503a9ca82ab754d4f/LICENSE.$licenseName"
    Set-Content -LiteralPath (Join-Path $binaryRoot "mpv-$licenseName.txt") -Value $fullLicense -Encoding utf8
}
Set-Content -LiteralPath (Join-Path $binaryRoot 'mpv-source.txt') -Encoding utf8 -Value @"
Spatial bundles mpv build mpv-x86_64-20261210-git-afd386480c.
Binary archive: $url
Archive SHA-256: $expectedHash
Player source: https://github.com/mpv-player/mpv/tree/afd386480c27e8556e9fdef503a9ca82ab754d4f
Build scripts and dependency source configuration: https://github.com/shinchiro/mpv-winbuild-cmake/tree/20261210
mpv licensing: https://github.com/mpv-player/mpv/blob/afd386480c27e8556e9fdef503a9ca82ab754d4f/Copyright
This build is pinned because Spatial relies on --ad=- to disallow PCM fallback.
For public redistribution, supply the corresponding source for the complete binary
and its linked dependencies as required by the licenses in this build.
"@
Write-Output 'Pinned mpv engine is ready.'
