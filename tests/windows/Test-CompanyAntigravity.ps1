# Runs offline on PowerShell 5.1 and pwsh. Uses only synthetic device data.
$ErrorActionPreference = 'Stop'
$source = Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) 'examples/company_ai_access/windows'
foreach ($name in @('Setup-CompanyAI.ps1', 'Start-CompanyAntigravity.ps1')) {
    $errors = $null; $tokens = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $source $name), [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw ($errors.Message -join ' ') }
    foreach ($fn in $ast.FindAll({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst]}, $true)) {
        . ([ScriptBlock]::Create($fn.Extent.Text))
    }
}

function Assert-Rejected([scriptblock]$Operation) {
    try { $null = & $Operation } catch { return }
    throw 'Expected Antigravity setup to reject this input.'
}

foreach ($selection in @('Antigravity', 'ClaudeAntigravity', 'CodexAntigravity', 'All')) {
    $plan = Get-CompanyToolPlan $selection @{Tools=$selection}
    if (-not $plan.install_antigravity -or $plan.tools -notcontains 'Antigravity') { throw 'Missing Antigravity installation plan.' }
}
foreach ($selection in @('Claude', 'Codex', 'Both')) {
    $plan = Get-CompanyToolPlan $selection @{Tools=$selection}
    if ($plan.install_antigravity -or $plan.tools -contains 'Antigravity') { throw "Unexpected Antigravity tool in $selection setup." }
}
if ((Get-CompanyToolPlan 'Both' @{}).install_antigravity -or
    (Get-CompanyToolPlan 'All' @{Tools='All';RefreshModelsOnly=$true}).install_antigravity) { throw 'Unexpected Antigravity install.' }
Assert-Rejected { Get-CompanyToolPlan 'Both' @{Tools='Both';InstallAntigravity=$true} }
& {
    $oldLocal = $env:LOCALAPPDATA
    try {
        $env:LOCALAPPDATA = [IO.Path]::GetTempPath()
        $script:product = [pscustomobject]@{ProductName='Antigravity';CompanyName='Google';ProductMajorPart=2;ProductMinorPart=35;ProductBuildPart=2}
        $script:signature = 'NotSigned'
        function Get-ItemProperty { return $null }
        function Test-Path { param($LiteralPath,$PathType); return $LiteralPath -like '*Antigravity.exe' }
        function Get-Item { param($LiteralPath); return [pscustomobject]@{FullName=$LiteralPath;VersionInfo=$script:product} }
        function Get-AuthenticodeSignature { return [pscustomobject]@{Status=$script:signature} }
        function Get-Command { throw 'The desktop app resolver looked up the managed shell command.' }
        $app = Get-AntigravityApp $true
        $expectedApp = Join-Path (Join-Path $env:LOCALAPPDATA 'Programs\Antigravity') 'Antigravity.exe'
        if ($app -cne $expectedApp) { throw 'The launcher did not select the installed desktop executable directly.' }
        $script:signature = 'HashMismatch'
        Assert-Rejected { Get-AntigravityApp $false }
        $script:signature = 'NotSigned'
        $script:product.ProductMinorPart = 14
        Assert-Rejected { Get-AntigravityApp $false }
        $script:product.ProductMinorPart = 35
        $script:product.ProductName = 'Antigravity IDE'
        Assert-Rejected { Get-AntigravityApp $false }
    } finally { $env:LOCALAPPDATA = $oldLocal }
}
$hostName = 'ai-dev.changdar-server.mooo.com'
$origin = 'https://' + $hostName
$state = Join-Path ([IO.Path]::GetTempPath()) $hostName
$device = [pscustomobject]@{portal=$origin;tools=@('Codex')}
Assert-Rejected { Get-AntigravityBaseUrl $device $state }
$url = Get-AntigravityBaseUrl $device $state -ForSetup
$device.tools = @('Codex', 'Antigravity')
if ($url -cne "$origin/company-ai/v1/antigravity" -or (Get-AntigravityBaseUrl $device $state) -cne $url) { throw 'Wrong inference origin.' }
$device.portal = 'https://example.org'
Assert-Rejected { Get-AntigravityBaseUrl $device $state }
$policy = @{base_url=$url; wire_protocol='openai'; models=@('gemini-3.8-flash','gpt-test'); default_model='gemini-3.8-flash'}
$models = @(Get-AntigravityModels $policy $url)
foreach ($change in @(@{base_url='https://example.org'}, @{base_url="$origin/company-ai"}, @{wire_protocol='genai'}, @{default_model='gpt-test'}, @{models=@('gemini-3.8-flash','bad,model')}, @{models='gemini-3.8-flash'})) {
    $invalid = $policy.Clone()
    foreach ($key in $change.Keys) { $invalid[$key] = $change[$key] }
    Assert-Rejected { Get-AntigravityModels $invalid $url }
}

$oldHeaders = $env:AGY_LLM_GATEWAY_HEADERS
$priorKey = $env:AGY_LLM_GATEWAY_API_KEY
$probe = Join-Path ([IO.Path]::GetTempPath()) ('agy child ' + [guid]::NewGuid() + '.ps1')
try {
    $env:AGY_LLM_GATEWAY_HEADERS = 'test-personal-header'
    [IO.File]::WriteAllText($probe, @'
if ($env:AGY_LLM_GATEWAY_URL -cne 'https://ai-dev.changdar-server.mooo.com/company-ai/v1/antigravity' -or
    $env:AGY_LLM_GATEWAY_API_KEY -cne 'synthetic-device-key' -or
    $env:AGY_LLM_GATEWAY_MODELS -cne 'gemini-3.8-flash,gpt-test' -or
    $env:AGY_LLM_GATEWAY_WIRE_PROTOCOL -cne 'openai' -or $env:AGY_LLM_GATEWAY_HEADERS) { exit 1 }
'@)
    $info = New-AntigravityProcessInfo (Get-Process -Id $PID).Path $url $models 'synthetic-device-key'
    if ($info.UseShellExecute -or $info.Arguments) { throw 'Unexpected launcher arguments.' }
    $info.Arguments = '-NoProfile -NonInteractive -File "' + $probe + '"'
    $child = [Diagnostics.Process]::Start($info)
    try { $child.WaitForExit(); if ($child.ExitCode -ne 0) { throw 'Bad child gateway configuration.' } }
    finally { $child.Dispose() }
    if ($env:AGY_LLM_GATEWAY_API_KEY -cne $priorKey -or $env:AGY_LLM_GATEWAY_HEADERS -cne 'test-personal-header') { throw 'Parent environment was changed.' }
} finally {
    $env:AGY_LLM_GATEWAY_HEADERS = $oldHeaders
    Remove-Item -LiteralPath $probe -ErrorAction SilentlyContinue
}

& {
    $root = Join-Path ([IO.Path]::GetTempPath()) ('company antigravity ' + [guid]::NewGuid())
    $bin = Join-Path $root 'bin'
    $direct = Join-Path $bin 'antigravity.cmd'
    $legacy = Join-Path $bin 'company-antigravity.cmd'
    $codex = Join-Path $bin 'codex.cmd'
    $script:fileSnapshots = [ordered]@{}
    # The published Windows shim targeted the signed launcher relative to its own directory.
    $signedLaunch = '"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy AllSigned -File "%~dp0..\Start-CompanyAntigravity.ps1"'
    $oldWrapper = @('@echo off', $signedLaunch, 'exit /b %ERRORLEVEL%', '') -join [Environment]::NewLine
    function Protect-Directory([string]$Path) { [IO.Directory]::CreateDirectory($Path) | Out-Null }
    $priorPath = $env:PATH
    try {
        [IO.Directory]::CreateDirectory($bin) | Out-Null
        [IO.File]::WriteAllText($legacy, $oldWrapper)
        [IO.File]::WriteAllText($codex, 'another selected tool')
        $wrapperPath = Set-CompanyAntigravityWrapper $root
        if ($wrapperPath -ne $direct -or (Test-Path -LiteralPath $legacy)) { throw 'The managed legacy command was not migrated.' }
        $wrapper = [IO.File]::ReadAllText($direct)
        $lines = [IO.File]::ReadAllLines($direct)
        if ($lines -notcontains $signedLaunch -or $lines -notcontains 'exit /b %ERRORLEVEL%') { throw 'Direct antigravity does not dispatch to its signed company launcher.' }
        if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {
            $env:PATH = $bin + ';' + $priorPath
            if ((Get-Command antigravity -CommandType Application).Source -ne $direct) { throw 'Windows did not resolve the ordinary antigravity command.' }
        }
        $null = Set-CompanyAntigravityWrapper $root
        if ([IO.File]::ReadAllText($direct) -cne $wrapper) { throw 'Repeated setup changed the direct command.' }
        Restore-FileSnapshots
        if ((Test-Path -LiteralPath $direct) -or [IO.File]::ReadAllText($legacy) -cne $oldWrapper) { throw 'Rollback did not restore the previous command.' }
        $script:fileSnapshots = [ordered]@{}
        & {
            Set-Alias antigravity Write-Output
            try { Enable-CompanyAntigravityCommand $root; throw 'Conflicting alias was accepted.' }
            catch { if ($_.Exception.Message -notlike '*takes precedence*') { throw } }
        }
        Restore-FileSnapshots
        if ((Test-Path -LiteralPath $direct) -or [IO.File]::ReadAllText($legacy) -cne $oldWrapper) { throw 'The failed upgrade lost the old command.' }
        $script:fileSnapshots = [ordered]@{}
        $personal = $oldWrapper.Replace('Start-CompanyAntigravity', 'Start-PrivateAntigravity')
        [IO.File]::WriteAllText($legacy, $personal)
        $null = Set-CompanyAntigravityWrapper $root
        if ([IO.File]::ReadAllText($legacy) -cne $personal) { throw 'An unrelated legacy command was removed.' }
        [IO.File]::WriteAllText($direct, 'personal direct command')
        Assert-Rejected { Set-CompanyAntigravityWrapper $root }
        if ([IO.File]::ReadAllText($direct) -cne 'personal direct command' -or
            [IO.File]::ReadAllText($codex) -cne 'another selected tool') { throw 'A personal command or another tool was overwritten.' }
    } finally {
        $env:PATH = $priorPath
        if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
    }
}

& {
    $script:checks = 0
    $script:saves = 0
    function Set-SetupStage {}
    function Enable-CompanyAntigravityCommand {}
    function Invoke-CompanyAntigravitySetup { $script:checks++; return $true }
    function Write-Atomic { $script:saves++ }
    $device = [pscustomobject]@{device_id='old-id';tools=@('Claude');confirmation_due_at=[DateTimeOffset]::UtcNow.AddDays(1).ToUnixTimeSeconds()}
    for ($i=0; $i -lt 2; $i++) {
        if (-not (Add-AntigravityToExistingDevice $device $device.tools $state)) { throw 'Valid device requested re-enrollment.' }
    }
    if ($script:saves -ne 1 -or $script:checks -ne 2 -or $device.device_id -ne 'old-id' -or
        ($device.tools -join ',') -ne 'Claude,Antigravity') { throw 'Existing device was not preserved across repeat runs.' }
    function Invoke-CompanyAntigravitySetup { throw 'Temporary VPN failure.' }
    Assert-Rejected { Add-AntigravityToExistingDevice $device $device.tools $state }
    function Invoke-CompanyAntigravitySetup { return $false }
    if (Add-AntigravityToExistingDevice $device $device.tools $state) { throw 'Revoked device was accepted.' }
    $device.confirmation_due_at = 1
    function Invoke-CompanyAntigravitySetup { throw 'Expired credential was used.' }
    if (Add-AntigravityToExistingDevice $device $device.tools $state) { throw 'Expired device was accepted.' }
}
Write-Host 'PASS: Antigravity tool selection, direct command migration and rollback, desktop launch, child-only credentials, model policy and device renewal.'
