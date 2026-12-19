# Dot-source helper: populates $Brand from brand.toml ($env:BRAND_FILE) and defines Expand-BrandTemplate.
$BrandRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$BrandFile = if ($env:BRAND_FILE) { Join-Path $BrandRoot $env:BRAND_FILE } else { Join-Path $BrandRoot 'brand.toml' }
$Brand = @{}
$section = ''
foreach ($line in Get-Content $BrandFile) {
  $l = $line.Trim()
  if ($l -match '^\[(.+)\]') { $section = $Matches[1].Trim(); continue }
  if ($section -notin 'product', 'identity', 'stable') { continue }
  if ($l -match '^([A-Za-z0-9_]+)\s*=\s*"((?:[^"\\]|\\.)*)"') {
    $Brand[$Matches[1]] = $Matches[2] -replace '\\(.)', '$1'
  }
}
foreach ($k in 'display_name', 'binary', 'cli_binary', 'app_id', 'env_prefix', 'vendor') {
  if (-not $Brand[$k]) { throw "$BrandFile has no $k" }
}
$Brand['app'] = $Brand['display_name']

function Expand-BrandTemplate([string] $In, [string] $Out, [hashtable] $Extra = @{}) {
  $vars = $Brand.Clone()
  foreach ($k in $Extra.Keys) { $vars[$k] = $Extra[$k] }
  $text = Get-Content -Raw $In
  $text = [regex]::Replace($text, '\{\{([a-z0-9_]+)\}\}', {
      param($m)
      $k = $m.Groups[1].Value
      if (-not $vars.ContainsKey($k)) { throw "${In}: unknown placeholder {{$k}}" }
      $vars[$k]
    })
  Set-Content -Path $Out -Value $text -Encoding utf8 -NoNewline
}
