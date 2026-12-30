# Request one to six frames from a local Hawk Log Server and save a gallery.
[CmdletBinding()]
param(
    [ValidatePattern('^[0-9]{4}[a-z0-9]+_[a-z0-9]+$')]
    [string]$MatchKey = '2026new_qm33',
    [ValidateCount(1,6)]
    [decimal[]]$Seconds = @(5.684, 39.381, 93.142),
    [ValidateRange(1,65535)]
    [int]$Port = 8787,
    [switch]$Open
)

$ErrorActionPreference = 'Stop'
$server = "http://127.0.0.1:$Port"
$headers = @{ Origin = $server; 'X-Hawk-Log-Server' = 'browser' }
$times = @($Seconds | ForEach-Object { [long]($_ * 1000000) })
$body = @{ match_key = $MatchKey; match_times_us = $times } | ConvertTo-Json -Compress
$rows = Invoke-RestMethod -Uri "$server/api/frames" -Method Post -ContentType 'application/json' -Headers $headers -Body $body
$folder = Join-Path $HOME ("Downloads\{0}-frames-{1}" -f $MatchKey, [guid]::NewGuid().ToString('N').Substring(0,8))
New-Item -ItemType Directory -Path $folder | Out-Null
$cards = for ($i = 0; $i -lt $rows.Count; $i++) {
    $row = $rows[$i]
    $requested = $row.requested_us / 1000000
    if ($row.error) {
        $reason = [System.Net.WebUtility]::HtmlEncode($row.error)
        Write-Warning "$requested s - $reason"
        "<figure><figcaption>Requested $requested s &middot; $reason</figcaption></figure>"
        continue
    }
    $actual = $row.actual_us / 1000000
    $video = $row.video_time_us / 1000000
    $name = "frame-$($i+1)-$($row.actual_us)us.jpg"
    [IO.File]::WriteAllBytes((Join-Path $folder $name), [Convert]::FromBase64String($row.jpeg_base64))
    $label = "Requested $requested s / Match $actual s / Video $video s"
    Write-Host $label
    "<figure><img src='$name' alt='Match at $actual seconds'><figcaption>$label</figcaption></figure>"
}
$page = Join-Path $folder 'index.html'
@"
<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>$MatchKey frames</title>
<style>body{margin:2em auto;padding:0 1em;max-width:920px;font:16px system-ui;background:#101c23;color:#ebf6f4}
figure{margin:0 0 2em}img{width:100%;border-radius:6px}figcaption{margin-top:.5em;color:#98dfcc;font-variant-numeric:tabular-nums}</style>
<h1>$MatchKey</h1><p>Match time starts at autonomous. Video time starts at the beginning of the file.</p>
$($cards -join [Environment]::NewLine)
"@ | Set-Content -LiteralPath $page -Encoding utf8
Write-Output $page
if ($Open) { Invoke-Item -LiteralPath $page }
