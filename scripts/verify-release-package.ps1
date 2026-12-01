#requires -Version 7.0

<#
.SYNOPSIS
ATT 2.0 发行包轻量安全门禁脚本。

.DESCRIPTION
对指定发行目录执行四项只读校验：
1. 必需发行文件与目录齐全且非空；
2. 防凭据与工程目录泄露（禁止 att.toml、work/、.att/、att.db 及疑似真实 API Key）；
3. 运行 att.exe --version 验证可执行与退出码为 0；
4. 若本机安装有 llvm-objdump 或 dumpbin，检查 att.exe 仅依赖 Windows 系统 DLL。

.PARAMETER DistDir
待校验的发行目录路径；默认为 dist。
#>
[CmdletBinding()]
param(
    [string]$DistDir = 'dist'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($DistDir)) {
    throw '-DistDir 不能为空。'
}

if ([System.IO.Path]::IsPathRooted($DistDir)) {
    $resolvedDist = [System.IO.Path]::GetFullPath($DistDir)
}
else {
    $cwdCandidate = [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $DistDir))
    if (Test-Path -LiteralPath $cwdCandidate -PathType Container) {
        $resolvedDist = $cwdCandidate
    }
    else {
        $resolvedDist = [System.IO.Path]::GetFullPath((Join-Path (Join-Path $PSScriptRoot '..') $DistDir))
    }
}

if (-not (Test-Path -LiteralPath $resolvedDist -PathType Container)) {
    throw "发行目录不存在: $resolvedDist"
}

$failures = [System.Collections.Generic.List[string]]::new()

# ---------------------------------------------------------------------------
# 1. 校验必需发行文件与目录齐全且非空
# ---------------------------------------------------------------------------
$requiredFiles = @(
    'att.exe',
    'att.example.toml',
    'README.md',
    'assets\plugins\ATT_NamePlate.js',
    'skills\translate-with-att\SKILL.md'
)

$requiredDirs = @(
    'scripts',
    'assets\fonts',
    'docs'
)

$fileCheckOk = $true
foreach ($relFile in $requiredFiles) {
    $fullPath = Join-Path $resolvedDist $relFile
    if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
        $failures.Add("缺失必需发行文件: $relFile")
        $fileCheckOk = $false
        continue
    }
    $item = Get-Item -LiteralPath $fullPath
    if ($item.Length -le 0) {
        $failures.Add("必需发行文件为空: $relFile")
        $fileCheckOk = $false
    }
}

foreach ($relDir in $requiredDirs) {
    $fullDir = Join-Path $resolvedDist $relDir
    if (-not (Test-Path -LiteralPath $fullDir -PathType Container)) {
        $failures.Add("缺失必需发行目录: $relDir")
        $fileCheckOk = $false
        continue
    }
    $nonEmptyFile = Get-ChildItem -LiteralPath $fullDir -File -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -gt 0 } |
        Select-Object -First 1
    if ($null -eq $nonEmptyFile) {
        $failures.Add("必需发行目录为空（不含非空文件）: $relDir")
        $fileCheckOk = $false
    }
}

if ($fileCheckOk) {
    Write-Output '[PASS] 1/4 必需发行文件与目录齐全且非空'
}
else {
    Write-Output '[FAIL] 1/4 必需发行文件或目录检查未通过'
}

# ---------------------------------------------------------------------------
# 2. 防凭据与工程数据泄露检查
# ---------------------------------------------------------------------------
$secretCheckOk = $true

$allEntries = @(Get-ChildItem -LiteralPath $resolvedDist -Force -Recurse -ErrorAction SilentlyContinue)
foreach ($entry in $allEntries) {
    $relPath = [System.IO.Path]::GetRelativePath($resolvedDist, $entry.FullName)
    $nameLower = $entry.Name.ToLowerInvariant()

    if (-not $entry.PSIsContainer -and $nameLower -eq 'att.toml') {
        $failures.Add("禁止发行包包含私有配置文件: $relPath")
        $secretCheckOk = $false
    }
    elseif ($entry.PSIsContainer -and ($nameLower -eq 'work' -or $nameLower -eq '.att')) {
        $failures.Add("禁止发行包包含工作目录: $relPath")
        $secretCheckOk = $false
    }
    elseif (-not $entry.PSIsContainer -and $nameLower -eq 'att.db') {
        $failures.Add("禁止发行包包含项目数据库: $relPath")
        $secretCheckOk = $false
    }
    elseif (-not $entry.PSIsContainer -and $nameLower -match '^\.env(\..+)?$' -and $nameLower -ne '.env.example') {
        $failures.Add("禁止发行包包含环境变量凭据文件: $relPath")
        $secretCheckOk = $false
    }
}

$scanExtensions = [System.Collections.Generic.HashSet[string]]::new(
    [string[]]@(
        '.toml', '.json', '.jsonl', '.md', '.txt', '.yml', '.yaml',
        '.ps1', '.py', '.js', '.ini', '.cfg', '.env'
    ),
    [System.StringComparer]::OrdinalIgnoreCase
)

$apiKeyPatterns = @(
    @{ Name = 'OpenAI/Anthropic/OpenRouter 风格密钥'; Regex = '(?<![A-Za-z0-9_-])sk-(?:proj-|ant-|or-v1-)?[A-Za-z0-9_-]{20,}' },
    @{ Name = 'Google/Gemini API 密钥'; Regex = '(?<![A-Za-z0-9_-])AIza[0-9A-Za-z_-]{30,}' },
    @{ Name = 'GitHub Token'; Regex = '(?<![A-Za-z0-9_-])(?:ghp_[0-9A-Za-z]{30,}|github_pat_[0-9A-Za-z_]{30,})' },
    @{ Name = 'AWS Access Key'; Regex = '(?<![A-Za-z0-9_-])AKIA[0-9A-Z]{16}(?![A-Za-z0-9])' },
    @{ Name = 'Slack Token'; Regex = '(?<![A-Za-z0-9_-])xox[baprs]-[0-9A-Za-z-]{10,}' }
)

$safePlaceholderPattern = '^(?:replace-with-api-key|your[-_]?api[-_]?key|example[-_]?key|test[-_]?key|<[^>]+>|x{4,}|\*{4,}|dummy|placeholder|changeme|sk-(?:test|example|your|replace|dummy|xxxx)[A-Za-z0-9_-]*)$'

foreach ($entry in $allEntries) {
    if ($entry.PSIsContainer) {
        continue
    }
    if (-not $scanExtensions.Contains($entry.Extension) -and $entry.Name -notmatch '^\.env') {
        continue
    }
    $relPath = [System.IO.Path]::GetRelativePath($resolvedDist, $entry.FullName)
    $lines = @(Get-Content -LiteralPath $entry.FullName -Encoding UTF8 -ErrorAction SilentlyContinue)
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        $lineNo = $i + 1

        foreach ($pat in $apiKeyPatterns) {
            $matches = [regex]::Matches($line, $pat.Regex)
            foreach ($m in $matches) {
                $val = $m.Value
                if ($val -match $safePlaceholderPattern) {
                    continue
                }
                if ($val -match '^sk-[xX*]{16,}$') {
                    continue
                }
                $failures.Add("疑似真实凭据泄露 ($($pat.Name)): ${relPath}:${lineNo}")
                $secretCheckOk = $false
            }
        }

        if ($entry.Extension.Equals('.toml', [System.StringComparison]::OrdinalIgnoreCase)) {
            $assign = [regex]::Match($line, '^[ \t]*api_key[ \t]*=[ \t]*(?:"(?<val>[^"]*)"|''(?<val>[^'']*)'')')
            if ($assign.Success) {
                $assignedVal = $assign.Groups['val'].Value.Trim()
                if ($assignedVal.Length -gt 0 -and $assignedVal -notmatch $safePlaceholderPattern) {
                    $failures.Add("TOML 存在未脱敏的显式 api_key 赋值: ${relPath}:${lineNo}")
                    $secretCheckOk = $false
                }
            }
        }
    }
}

if ($secretCheckOk) {
    Write-Output '[PASS] 2/4 凭据与工程数据泄露检查通过'
}
else {
    Write-Output '[FAIL] 2/4 检测到凭据或工作目录泄露风险'
}

# ---------------------------------------------------------------------------
# 3. 运行 att.exe --version 验证退出码为 0
# ---------------------------------------------------------------------------
$attExe = Join-Path $resolvedDist 'att.exe'
if (Test-Path -LiteralPath $attExe -PathType Leaf) {
    $versionOut = (& $attExe --version 2>&1 | Out-String).Trim()
    $versionExit = $LASTEXITCODE
    if ($versionExit -ne 0 -or [string]::IsNullOrWhiteSpace($versionOut)) {
        $failures.Add("att.exe --version 校验失败: exit=$versionExit output='$versionOut'")
        Write-Output '[FAIL] 3/4 att.exe --version 执行异常'
    }
    else {
        Write-Output "[PASS] 3/4 att.exe --version 验证通过: $versionOut"
    }
}
else {
    Write-Output '[FAIL] 3/4 跳过 att.exe --version（文件缺失）'
}

# ---------------------------------------------------------------------------
# 4. PE 依赖检查（若本机有 llvm-objdump 或 dumpbin）
# ---------------------------------------------------------------------------
function Test-WindowsSystemDependencies {
    param([Parameter(Mandatory)][string]$Executable)

    $tool = Get-Command llvm-objdump -ErrorAction SilentlyContinue
    $mode = $null
    if ($null -ne $tool) {
        $mode = 'llvm-objdump'
        $output = & $tool.Source -p $Executable 2>&1
        $pattern = '^\s*DLL Name:\s*(?<name>\S+)\s*$'
    }
    else {
        $tool = Get-Command dumpbin -ErrorAction SilentlyContinue
        if ($null -eq $tool) {
            Write-Output '[SKIP] 4/4 本机未检测到 llvm-objdump 或 dumpbin，跳过 PE 依赖检查'
            return
        }
        $mode = 'dumpbin'
        $output = & $tool.Source /DEPENDENTS $Executable 2>&1
        $pattern = '^\s*(?<name>[A-Za-z0-9._-]+\.dll)\s*$'
    }

    if ($LASTEXITCODE -ne 0) {
        $failures.Add("读取 PE 依赖失败 ($mode): $Executable")
        Write-Output "[FAIL] 4/4 PE 依赖读取失败 ($mode)"
        return
    }

    $dependencies = @(
        $output |
            Select-String -Pattern $pattern |
            ForEach-Object { $_.Matches[0].Groups['name'].Value.ToLowerInvariant() } |
            Sort-Object -Unique
    )
    if ($dependencies.Count -eq 0) {
        $failures.Add("未能从 $mode 输出中解析到任何 PE 依赖 DLL: $Executable")
        Write-Output "[FAIL] 4/4 未解析到任何 PE 依赖 ($mode)"
        return
    }

    $systemDlls = @(
        'advapi32.dll', 'bcrypt.dll', 'bcryptprimitives.dll', 'crypt32.dll',
        'gdi32.dll', 'iphlpapi.dll', 'kernel32.dll', 'ntdll.dll',
        'ole32.dll', 'oleaut32.dll', 'rpcrt4.dll', 'secur32.dll',
        'shell32.dll', 'shlwapi.dll', 'ucrtbase.dll', 'user32.dll',
        'userenv.dll', 'version.dll', 'winhttp.dll', 'ws2_32.dll'
    )

    $unexpected = @(
        $dependencies | Where-Object {
            $_ -notmatch '^(api-ms-win-|ext-ms-win-)' -and $_ -notin $systemDlls
        }
    )

    if ($unexpected.Count -gt 0) {
        $hint = if ($unexpected -match '^(vcruntime|msvcp)') {
            '（若需零 VC++ 运行库依赖，请使用 -C target-feature=+crt-static 构建）'
        }
        else {
            ''
        }
        $failures.Add("att.exe 依赖非 Windows 系统 DLL: $($unexpected -join ', ')$hint")
        Write-Output "[FAIL] 4/4 PE 依赖检查发现非系统 DLL ($mode): $($unexpected -join ', ')"
        return
    }

    Write-Output "[PASS] 4/4 PE 依赖检查通过 ($mode，共 $($dependencies.Count) 个 Windows 系统 DLL)"
}

if (Test-Path -LiteralPath $attExe -PathType Leaf) {
    Test-WindowsSystemDependencies -Executable $attExe
}
else {
    Write-Output '[FAIL] 4/4 跳过 PE 依赖检查（att.exe 缺失）'
}

if ($failures.Count -gt 0) {
    Write-Error ("发行包安全门禁校验失败（共 $($failures.Count) 项）：`n - " + ($failures -join "`n - "))
    exit 1
}

Write-Output "ATT 2.0 发行包安全门禁全部通过: $resolvedDist"
exit 0
