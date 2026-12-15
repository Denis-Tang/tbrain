<#
.SYNOPSIS
  构建 Tbrain 安装包（NSIS，含 tbrain.exe 命令行工具）与自动更新清单 latest-v2.json。

.DESCRIPTION
  1. 跑测试（可用 -SkipTests 跳过）
  2. 构建 tbrain.exe、tbrain-embed.exe 并放到 Tauri sidecar 位置
  3. 用更新签名私钥构建并签名安装包
  4. 生成 latest-v2.json，产物统一放到 dist\release\v<版本>\
  5. 加 -Publish 时用 gh 创建 GitHub Release 并上传（默认只构建不发布）

  latest-v2.json 与旧版 0.7.x 使用的 latest.json 刻意区分：两者同在 GitHub 的
  “最新 Release” 下，旧版客户端读不到 V2 清单，只会提示尚未提供更新信息。

  版本号只在根目录 Cargo.toml 的 [workspace.package] version 里改一处。
  私钥默认读取 %USERPROFILE%\.tauri\tbrain-updater.key，可用 -KeyPath 指定。
  私钥丢失后已安装的客户端将无法再验证新版本，请自行备份。

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\release.ps1
  powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "修复推送误触发" -Publish
#>
param(
  [string]$KeyPath = "$env:USERPROFILE\.tauri\tbrain-updater.key",
  [string]$KeyPassword = "",
  [string]$Notes = "",
  [string]$Repo = "Denis-Tang/tbrain",
  [string]$OutDir = "",
  [switch]$SkipTests,
  [switch]$Publish
)

$ErrorActionPreference = "Stop"
$root = Resolve-Path "$PSScriptRoot\.."
Set-Location $root

if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target" }
$target = $env:CARGO_TARGET_DIR
$triple = "x86_64-pc-windows-msvc"

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw "无法从 Cargo.toml 读取版本号" }
$tag = "v$version"
Write-Host "==> Tbrain $version" -ForegroundColor Cyan

if (-not (Test-Path $KeyPath)) { throw "找不到更新签名私钥：$KeyPath" }

if (-not $SkipTests) {
  Write-Host "==> cargo test" -ForegroundColor Cyan
  cargo test --workspace -j 4
  if ($LASTEXITCODE -ne 0) { throw "测试未通过，已停止发布" }
}

Write-Host "==> 构建 tbrain.exe 与 tbrain-embed.exe（向量兜底的推理小程序，见 docs/VECTOR.md）" -ForegroundColor Cyan
cargo build -p tbrain-cli -p tbrain-embed --release -j 4
if ($LASTEXITCODE -ne 0) { throw "tbrain.exe / tbrain-embed.exe 构建失败" }
$binDir = "crates\tbrain-desktop\binaries"
New-Item -ItemType Directory -Force $binDir | Out-Null
Copy-Item "$target\release\tbrain.exe" "$binDir\tbrain-$triple.exe" -Force
Copy-Item "$target\release\tbrain-embed.exe" "$binDir\tbrain-embed-$triple.exe" -Force

Write-Host "==> 构建并签名安装包" -ForegroundColor Cyan
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content -Raw $KeyPath
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $KeyPassword
Push-Location crates\tbrain-desktop
try {
  npx --yes @tauri-apps/cli@2.13.0 build --config tauri.bundle.json
  if ($LASTEXITCODE -ne 0) { throw "安装包构建失败" }
} finally {
  Pop-Location
  Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
  Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
}

$nsisDir = "$target\release\bundle\nsis"
$setup = Get-ChildItem $nsisDir -Filter "*_${version}_x64-setup.exe" | Select-Object -First 1
if (-not $setup) { throw "找不到安装包：$nsisDir" }
$sigFile = "$($setup.FullName).sig"
if (-not (Test-Path $sigFile)) { throw "找不到签名文件：$sigFile" }

$out = if ($OutDir) { Join-Path $OutDir $tag } else { "dist\release\$tag" }
New-Item -ItemType Directory -Force $out | Out-Null
$outFull = (Resolve-Path $out).Path
if ($outFull -match '[^\x00-\x7F]') {
  Write-Warning ("产物路径含非英文字符：$outFull`n" +
    "  系统开启了 [Beta: 使用 Unicode UTF-8 提供全球语言支持] 时，NSIS 安装包放在这类路径下运行会报" +
    " `"Error writing temporary file`"。本机测试请把安装包复制到纯英文路径，或用 -OutDir 指定英文目录。")
}
Copy-Item $setup.FullName $out -Force
Copy-Item $sigFile $out -Force

$assetName = $setup.Name
$manifest = [ordered]@{
  version   = $version
  notes     = $Notes
  pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
  platforms = [ordered]@{
    "windows-x86_64" = [ordered]@{
      signature = (Get-Content -Raw $sigFile).Trim()
      url       = "https://github.com/$Repo/releases/download/$tag/$assetName"
    }
  }
}
$json = $manifest | ConvertTo-Json -Depth 5
[System.IO.File]::WriteAllText((Join-Path (Resolve-Path $out) "latest-v2.json"), $json, (New-Object System.Text.UTF8Encoding $false))

Write-Host ""
Write-Host "==> 产物：$out" -ForegroundColor Green
Get-ChildItem $out | ForEach-Object { Write-Host "    $($_.Name)  ($([math]::Round($_.Length / 1MB, 2)) MB)" }

if ($Publish) {
  Write-Host "==> 发布到 GitHub Release $tag" -ForegroundColor Cyan
  $noteArg = if ($Notes) { $Notes } else { "Tbrain $version" }
  gh release create $tag "$out\$assetName" "$out\latest-v2.json" --repo $Repo --title "Tbrain $version" --notes $noteArg
  if ($LASTEXITCODE -ne 0) { throw "发布失败" }
} else {
  Write-Host ""
  Write-Host "未发布。确认无误后可执行：" -ForegroundColor Yellow
  Write-Host "  gh release create $tag `"$out\$assetName`" `"$out\latest-v2.json`" --repo $Repo --title `"Tbrain $version`" --notes `"...`""
}
