# Windows Antigravity App. The gateway key is scoped to the desktop app's process tree.
[CmdletBinding(DefaultParameterSetName='Launch')]
param(
    [Parameter(Mandatory=$true, ParameterSetName='Prepare')][switch]$Prepare,
    [Parameter(ParameterSetName='Prepare')][switch]$InstallIfMissing,
    [Parameter(Mandatory=$true, ParameterSetName='Check')][switch]$CheckAccess,
    [Parameter(ParameterSetName='Launch')][switch]$ShowErrors
)
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

function Find-AntigravityApp {
    # The shell resolves antigravity to the company wrapper. Launch the desktop
    # executable by its installed path so this lookup cannot invoke the wrapper.
    $folders = @((Join-Path $env:LOCALAPPDATA 'Programs\Antigravity'))
    $install = Get-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\121a0be4-63bd-531e-acf8-fc3924c7e984' -ErrorAction SilentlyContinue
    if ($install.InstallLocation -and [IO.Path]::IsPathRooted($install.InstallLocation) -and
        $install.InstallLocation -notlike '\\*' -and $install.DisplayName -match '^Antigravity(?: [0-9.]+)?$' -and
        $install.Publisher -in @('Google', 'Google LLC')) { $folders += $install.InstallLocation }
    if ($env:ProgramFiles) { $folders += (Join-Path $env:ProgramFiles 'Antigravity') }
    foreach ($folder in ($folders | Select-Object -Unique)) {
        $file = Join-Path $folder 'Antigravity.exe'
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { continue }
        $item = Get-Item -LiteralPath $file
        $info = $item.VersionInfo
        $version = [version]::new($info.ProductMajorPart, $info.ProductMinorPart, $info.ProductBuildPart)
        if ($info.ProductName -eq 'Antigravity' -and $info.CompanyName -in @('Google', 'Google LLC') -and $version -ge [version]'2.15.0') {
            # Google signs the NSIS installer. The Electron binary in its
            # official 2.35.2 payload is unsigned. Validate any signature present.
            $sig = Get-AuthenticodeSignature -LiteralPath $item.FullName
            if ($sig.Status -ne 'NotSigned' -and
                ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.GetNameInfo('SimpleName', $false) -ne 'Google LLC')) {
                throw 'Antigravity has an unexpected executable signature. Reinstall the official Antigravity App.'
            }
            return $item.FullName
        }
    }
}

function Get-AntigravityApp([bool]$Install) {
    $app = Find-AntigravityApp
    if ($app) { return $app }
    if ($Install) {
        $winget = Join-Path $env:LOCALAPPDATA 'Microsoft\WindowsApps\winget.exe'
        if (Test-Path -LiteralPath $winget -PathType Leaf) {
            & $winget install --id Google.Antigravity --exact --source winget --scope user --silent --accept-source-agreements --accept-package-agreements | Out-Host
            if ($LASTEXITCODE -eq 0) { $app = Find-AntigravityApp }
        }
    }
    if (-not $app) { throw 'Install Google Antigravity App 2.15.0 or later from https://antigravity.google/download and run setup again.' }
    return $app
}

function Get-AntigravityBaseUrl($Device, [string]$StateDirectory, [switch]$ForSetup) {
    $origins = @('https://ai-dev.changdar-server.mooo.com', 'https://ai.changdar-server.mooo.com', 'https://changdar-server.mooo.com')
    if ($origins -cnotcontains $Device.portal -or (-not $ForSetup -and $Device.tools -notcontains 'Antigravity') -or
        (Split-Path $StateDirectory -Leaf) -ne ([uri]$Device.portal).Host) {
        throw 'Run company Antigravity setup for this Windows account first.'
    }
    return $Device.portal + '/company-ai/v1/antigravity'
}

function Get-AntigravityModels($Policy, [string]$BaseUrl) {
    $models = @($Policy.models)
    if ($Policy.models -isnot [array] -or $Policy.base_url -cne $BaseUrl -or $Policy.wire_protocol -cne 'openai' -or
        -not $models.Count -or $Policy.default_model -cne $models[0] -or
        (@($models | Select-Object -Unique).Count -ne $models.Count)) { throw 'Invalid company Antigravity policy.' }
    foreach ($model in $models) {
        if ($model -isnot [string] -or $model -cnotmatch '\A[A-Za-z0-9._/-]{1,200}\z') { throw 'Invalid company Antigravity model.' }
    }
    return $models
}

function Assert-AntigravityAdminPolicy([string]$BaseUrl) {
    $path = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'Antigravity\admin_settings.json'
    if (-not (Test-Path -LiteralPath $path)) { return }
    try { $policy = [IO.File]::ReadAllText($path) | ConvertFrom-Json }
    catch { throw 'Antigravity administrator settings could not be read. Contact IT.' }
    $gateway = $policy.gateway
    $authorizationHeaders = @($gateway.customHeaders.PSObject.Properties.Name | Where-Object { $_ -in @('Authorization', 'x-api-key') })
    if (($null -ne $gateway.enabled -and $gateway.enabled -ne $true) -or
        ($null -ne $gateway.url -and $gateway.url -cne $BaseUrl) -or $null -ne $gateway.apiKey -or
        ($null -ne $gateway.wireProtocol -and $gateway.wireProtocol -cne 'openai') -or $authorizationHeaders.Count) {
        throw 'Antigravity administrator settings override the employee gateway connection. Contact IT.'
    }
}

function New-AntigravityProcessInfo([string]$Executable, [string]$BaseUrl, [string[]]$Models, [string]$Key) {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Executable
    $info.WorkingDirectory = Split-Path $Executable -Parent
    $info.UseShellExecute = $false
    foreach ($name in @($info.EnvironmentVariables.Keys)) {
        if ($name -like 'AGY_LLM_GATEWAY_*') { $info.EnvironmentVariables.Remove($name) }
    }
    $info.EnvironmentVariables['AGY_LLM_GATEWAY_URL'] = $BaseUrl
    $info.EnvironmentVariables['AGY_LLM_GATEWAY_WIRE_PROTOCOL'] = 'openai'
    $info.EnvironmentVariables['AGY_LLM_GATEWAY_MODELS'] = $Models -join ','
    $info.EnvironmentVariables['AGY_LLM_GATEWAY_API_KEY'] = $Key
    return $info
}

try {
    $executable = Get-AntigravityApp ([bool]$InstallIfMissing)
    if ($Prepare) { return }
    $devicePath = Join-Path $PSScriptRoot 'device.json'
    $device = [IO.File]::ReadAllText($devicePath) | ConvertFrom-Json
    $baseUrl = Get-AntigravityBaseUrl $device $PSScriptRoot -ForSetup:$CheckAccess
    Assert-AntigravityAdminPolicy $baseUrl
    if (-not $CheckAccess) {
        $session = (Get-Process -Id $PID).SessionId
        if (Get-Process -Name Antigravity -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }) {
            throw 'Quit Antigravity completely, including its tray icon, then run antigravity or open ChangDar AI - Antigravity from Start.'
        }
    }
    $shell = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
    $key = & $shell -NoProfile -NonInteractive -ExecutionPolicy AllSigned -File (Join-Path $PSScriptRoot 'Get-CompanyAIKey.ps1')
    if ($LASTEXITCODE -ne 0 -or -not $key) { throw 'Company credential is unavailable. Run company setup again.' }
    try {
        $policy = Invoke-RestMethod -Uri ($baseUrl + '/config') -Headers @{ Authorization = ('Bearer ' + $key) } -TimeoutSec 20 -MaximumRedirection 0
    } catch {
        $failure = $_
        $code = ''
        try { $code = [string](($failure.ErrorDetails.Message | ConvertFrom-Json).detail.code) } catch { }
        if ($CheckAccess -and [int]$failure.Exception.Response.StatusCode -eq 401 -and
            $code -in @('ai_access_invalid_key', 'ai_access_confirmation_required', 'ai_access_activation_required')) {
            Write-Host 'Company device approval must be renewed.'
            exit 2
        }
        throw 'Company Antigravity access could not be verified. Check your VPN and device approval.'
    }
    $models = @(Get-AntigravityModels $policy $baseUrl)
    if ($CheckAccess) { Write-Host ('Antigravity models: ' + ($models -join ', ')); return }
    $info = New-AntigravityProcessInfo $executable $baseUrl $models $key
    $process = [Diagnostics.Process]::Start($info)
    $process.Dispose()
} catch {
    $message = $_.Exception.Message
    [Console]::Error.WriteLine($message)
    if ($ShowErrors) {
        Add-Type -AssemblyName System.Windows.Forms
        [void][System.Windows.Forms.MessageBox]::Show($message, 'ChangDar AI - Antigravity')
    }
    exit 1
} finally {
    if ($info) { $info.EnvironmentVariables.Remove('AGY_LLM_GATEWAY_API_KEY') }
    $key = $null
}
