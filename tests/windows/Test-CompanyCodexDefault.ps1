# Managed launch precedence: no network, credentials, enrollment or user settings.
[CmdletBinding()]
param([string]$Source=(Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) 'examples\company_ai_access\windows\Start-CompanyCodex.ps1'))
$ErrorActionPreference='Stop'
$tokens=$null;$errors=$null
$ast=[Management.Automation.Language.Parser]::ParseFile($Source,[ref]$tokens,[ref]$errors)
if($errors.Count){throw 'Launcher syntax failure'}
foreach($f in $ast.FindAll({param($n)$n -is [Management.Automation.Language.FunctionDefinitionAst]},$true)){. ([ScriptBlock]::Create($f.Extent.Text))}
$setup=[Management.Automation.Language.Parser]::ParseFile((Join-Path (Split-Path $Source -Parent) 'Setup-CompanyAI.ps1'),[ref]$tokens,[ref]$errors)
foreach($f in $setup.FindAll({param($n)$n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Get-PreferredPathWithDirectory'},$true)){. ([ScriptBlock]::Create($f.Extent.Text))}
$preferred='C:\CompanyAI\bin'
foreach($path in @('C:\Native;C:\System', 'C:\Native;"c:/companyai/bin/";C:\System', 'C:\CompanyAI\bin;C:\Native;C:\System;C:\CompanyAI\bin')) {
    $actual=Get-PreferredPathWithDirectory $path $preferred
    if($actual -ne 'C:\CompanyAI\bin;C:\Native;C:\System'){throw 'Managed launcher did not take precedence while preserving other PATH entries'}
    if((Get-PreferredPathWithDirectory $actual $preferred) -ne $actual){throw 'Preferred PATH merge is not idempotent'}
}
if((Get-PreferredPathWithDirectory '' $preferred) -ne $preferred){throw 'Empty preferred PATH failed'}
$root=Join-Path ([IO.Path]::GetTempPath()) ('Company model '+[Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($root)|Out-Null
try {
    $catalog=Get-Content -LiteralPath (Join-Path $PSScriptRoot '../../examples/company_ai_access/codex-models.example.json') -Raw | ConvertFrom-Json
    $models=@($catalog.models | ForEach-Object { $_.slug })
    $metadata=@{models=$models;default_model='gemini-3.8-flash'}
    [IO.File]::WriteAllText((Join-Path $root 'models.json'),(@{models=@($models|ForEach-Object{@{slug=$_}})}|ConvertTo-Json -Depth 10))
    foreach($model in $models+@('gpt-5.6-sol','kimi-k2.6')) {
        [IO.File]::WriteAllText((Join-Path $root 'config.toml'),("model = `"$model`"`n[features]`ndaemon_auto_start = false`n"))
        $flags=@(Get-CompanyCodexLaunchOverrides $root $metadata)
        $expected=$model;if($models -cnotcontains $model){$expected=$models[0]}
        if($flags.Count -ne 8 -or $flags[1] -ne ('model="'+$expected+'"') -or $flags[3] -ne 'model_provider="company_ai"' -or $flags[5] -ne ('model_catalog_json='+ (ConvertTo-Json (Join-Path $root 'models.json') -Compress)) -or $flags[7] -ne 'features.daemon_auto_start=false'){throw 'Managed launch defaults were not pinned'}
        $forward=@($flags)+@('-m','gemini-4-argon','argument with spaces')
        if($forward[9] -ne 'gemini-4-argon' -or $forward[10] -ne 'argument with spaces'){throw 'Explicit model or literal arguments were lost'}
    }
    [IO.File]::WriteAllText((Join-Path $root 'models.json'),'{"models":[{"slug":"gpt-5.6-sol"}]}')
    $rejected=$false
    try{$null=Get-CompanyCodexLaunchOverrides $root $metadata}catch{$rejected=$true}
    if(-not $rejected){throw 'An unexpected model catalog was accepted'}
    $legacy = @('gemini-3.8-flash','gemini-3.5-flash-lite','gemini-4-argon')
    [IO.File]::WriteAllText((Join-Path $root 'models.json'),(@{models=@($legacy|ForEach-Object{@{slug=$_}})}|ConvertTo-Json -Depth 10))
    $flags=@(Get-CompanyCodexLaunchOverrides $root @{})
    if ($flags[1] -ne 'model="gemini-3.8-flash"') { throw 'Legacy install metadata did not retain its default' }
    Write-Host 'PASS: company default, all saved choices, exact alias casing, catalog/provider/daemon precedence and legacy install metadata.'
}finally{Remove-Item -LiteralPath $root -Recurse -Force}
