#requires -Version 7.0
<#
.SYNOPSIS
Refresh the Qilan `session` cookie automatically and push it to node_list.

.DESCRIPTION
Qilan's /admin/login is protected by Cloudflare Turnstile. Turnstile rejects
headless Chromium and datacenter IPs, so this helper runs on a Windows desktop
with a real Chrome installation: it opens the login page in a normal Chrome
window placed off-screen, waits for Turnstile to issue a token, submits the
account, reads the resulting `session` cookie through Chrome DevTools Protocol,
stores it locally, and writes it to node_list via the admin settings API.

Credentials live in a local config file outside the git repository (default:
%LOCALAPPDATA%\NodeListQilan\config.json). They are never written to the
repository or printed to the log.

.EXAMPLE
pwsh -File deploy/qilan-session-refresh.ps1
pwsh -File deploy/qilan-session-refresh.ps1 -ForceLogin
#>
[CmdletBinding()]
param(
    [string]$ConfigPath = $(if ($env:QILAN_REFRESH_CONFIG) { $env:QILAN_REFRESH_CONFIG } else { Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'NodeListQilan\config.json' }),
    [switch]$ForceLogin,
    [switch]$SkipPush
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$script:Cdp = $null
$script:ChromePath = $null
$script:ChromeProfile = $null
$script:LogPath = $null

function Write-RefreshLog {
    param([string]$Message)
    $line = "[{0}] {1}" -f (Get-Date).ToString('yyyy-MM-ddTHH:mm:ssK'), $Message
    if ($script:LogPath) {
        try {
            $dir = Split-Path -Parent $script:LogPath
            if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
            if ((Test-Path -LiteralPath $script:LogPath) -and ((Get-Item -LiteralPath $script:LogPath).Length -gt 2MB)) {
                Move-Item -LiteralPath $script:LogPath -Destination ($script:LogPath + '.old') -Force
            }
            [System.IO.File]::AppendAllText($script:LogPath, $line + [Environment]::NewLine, [System.Text.UTF8Encoding]::new($false))
        } catch { }
    }
    Write-Output $line
}

function Protect-PrivateFile {
    param([string]$Path)
    try {
        $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
        $acl = Get-Acl -LiteralPath $Path
        $acl.SetAccessRuleProtection($true, $false)
        foreach ($rule in @($acl.Access)) { [void]$acl.RemoveAccessRule($rule) }
        $rule = New-Object System.Security.AccessControl.FileSystemAccessRule(
            $sid,
            [System.Security.AccessControl.FileSystemRights]::FullControl,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        $acl.SetAccessRule($rule)
        Set-Acl -LiteralPath $Path -AclObject $acl
    } catch {
        Write-RefreshLog "warning: could not tighten ACL on $Path ($($_.Exception.Message))"
    }
}

function Read-JsonFile {
    param([string]$Path)
    return (Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json)
}

function Write-JsonPrivate {
    param([string]$Path, $Object)
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $json = $Object | ConvertTo-Json -Depth 8
    $tmp = $Path + '.tmp'
    [System.IO.File]::WriteAllText($tmp, $json, [System.Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $tmp -Destination $Path -Force
    Protect-PrivateFile -Path $Path
}

function Get-FreeTcpPort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try { return ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port }
    finally { $listener.Stop() }
}

function Stop-ChromeForProfile {
    param([string]$ProfileDir)
    try {
        Get-CimInstance Win32_Process -Filter "Name = 'chrome.exe'" | Where-Object {
            $_.CommandLine -and $_.CommandLine.IndexOf($ProfileDir, [StringComparison]::OrdinalIgnoreCase) -ge 0
        } | ForEach-Object {
            Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
        }
    } catch { }
}

function Start-ChromeForLogin {
    param([string]$ChromePath, [string]$ProfileDir)
    if (-not (Test-Path -LiteralPath $ChromePath)) {
        throw "Chrome not found at $ChromePath"
    }
    Stop-ChromeForProfile -ProfileDir $ProfileDir
    $port = Get-FreeTcpPort
    $lock = Join-Path $ProfileDir 'SingletonLock'
    if (Test-Path -LiteralPath $lock) { Remove-Item -LiteralPath $lock -Force -ErrorAction SilentlyContinue }
    $args = @(
        "--remote-debugging-port=$port",
        "--user-data-dir=`"$ProfileDir`"",
        '--window-size=1024,768',
        '--window-position=-32000,-32000',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-session-crashed-bubble',
        '--hide-crash-restore-bubble',
        'about:blank'
    )
    $proc = Start-Process -FilePath $ChromePath -ArgumentList $args -PassThru
    $version = $null
    for ($i = 0; $i -lt 60; $i++) {
        try {
            $version = Invoke-RestMethod -Uri "http://127.0.0.1:$port/json/version" -TimeoutSec 1
            if ($version) { break }
        } catch { }
        if ($proc.HasExited) { throw "Chrome exited before DevTools became available" }
        Start-Sleep -Milliseconds 500
    }
    if (-not $version) {
        try { & taskkill.exe /PID $proc.Id /T /F *> $null } catch { }
        throw "Chrome DevTools did not start on port $port"
    }
    return [pscustomobject]@{ Process = $proc; Port = $port; ProfileDir = $ProfileDir }
}

function Open-CdpSocket {
    param([string]$WebSocketUrl)
    $socket = [System.Net.WebSockets.ClientWebSocket]::new()
    $socket.ConnectAsync([Uri]$WebSocketUrl, [System.Threading.CancellationToken]::None).GetAwaiter().GetResult()
    $script:Cdp = [pscustomobject]@{ Socket = $socket; NextId = 0 }
}

function Close-CdpSocket {
    if ($null -ne $script:Cdp) {
        try { $script:Cdp.Socket.Dispose() } catch { }
        $script:Cdp = $null
    }
}

function Invoke-Cdp {
    param([string]$Method, [hashtable]$Params = @{})
    if ($null -eq $script:Cdp) { throw 'CDP socket is not open' }
    $script:Cdp.NextId++
    $id = $script:Cdp.NextId
    $request = @{ id = $id; method = $Method }
    if ($Params.Count -gt 0) { $request.params = $Params }
    $json = $request | ConvertTo-Json -Depth 12 -Compress
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($json)
    $segment = [System.ArraySegment[byte]]::new($bytes)
    $script:Cdp.Socket.SendAsync($segment, [System.Net.WebSockets.WebSocketMessageType]::Text, $true, [System.Threading.CancellationToken]::None).GetAwaiter().GetResult()
    $buffer = [byte[]]::new(65536)
    while ($true) {
        $stream = [System.IO.MemoryStream]::new()
        try {
            do {
                $seg = [System.ArraySegment[byte]]::new($buffer)
                $result = $script:Cdp.Socket.ReceiveAsync($seg, [System.Threading.CancellationToken]::None).GetAwaiter().GetResult()
                $stream.Write($buffer, 0, $result.Count)
            } while (-not $result.EndOfMessage)
            $text = [System.Text.Encoding]::UTF8.GetString($stream.ToArray())
        } finally {
            $stream.Dispose()
        }
        $message = $text | ConvertFrom-Json -Depth 20
        if ($message.id -eq $id) {
            if ($message.error) { throw ("CDP {0} failed: {1}" -f $Method, $message.error.message) }
            return $message.result
        }
    }
}

function Invoke-JsExpression {
    param([string]$Expression)
    $result = Invoke-Cdp -Method 'Runtime.evaluate' -Params @{
        expression = $Expression
        returnByValue = $true
        awaitPromise = $true
    }
    if ($result.exceptionDetails) {
        $detail = ''
        if ($result.exceptionDetails.exception -and $result.exceptionDetails.exception.description) {
            $detail = $result.exceptionDetails.exception.description
        } elseif ($result.exceptionDetails.text) {
            $detail = $result.exceptionDetails.text
        }
        throw "page script failed: $detail"
    }
    return $result.result.value
}

function Test-QilanSession {
    param([string]$Session, [string]$BaseUrl)
    $headers = @{
        Accept = 'application/json'
        Referer = ($BaseUrl.TrimEnd('/') + '/')
        'User-Agent' = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36'
        Cookie = 'session=' + $Session
    }
    try {
        $resp = Invoke-WebRequest -Uri ($BaseUrl.TrimEnd('/') + '/api/nodes?page=1&limit=1') -Headers $headers -TimeoutSec 30
        if ($resp.StatusCode -ne 200) { return [pscustomobject]@{ Valid = $false; Authoritative = $true; Detail = "HTTP $($resp.StatusCode)" } }
        $payload = $resp.Content | ConvertFrom-Json
        $hasItem = $payload.data -and @($payload.data).Count -gt 0
        $hasLink = $hasItem -and -not [string]::IsNullOrWhiteSpace([string]$payload.data[0].link)
        if ($hasLink) { return [pscustomobject]@{ Valid = $true; Authoritative = $true; Detail = 'ok' } }
        return [pscustomobject]@{ Valid = $false; Authoritative = $true; Detail = 'session returned no share link' }
    } catch {
        $status = 0
        try { $status = [int]$_.Exception.Response.StatusCode } catch { }
        if ($status -in 401, 403) {
            return [pscustomobject]@{ Valid = $false; Authoritative = $true; Detail = "HTTP $status" }
        }
        return [pscustomobject]@{ Valid = $false; Authoritative = $false; Detail = $_.Exception.Message }
    }
}

function Login-QilanWithChrome {
    param($Config)
    $baseUrl = ([string]$Config.qilanBaseUrl).TrimEnd('/')
    if (-not $baseUrl) { $baseUrl = 'https://www.qilan.de' }
    $profileDir = $script:ChromeProfile
    if (-not (Test-Path -LiteralPath $profileDir)) { New-Item -ItemType Directory -Path $profileDir -Force | Out-Null }

    $launch = Start-ChromeForLogin -ChromePath $script:ChromePath -ProfileDir $profileDir
    $tab = $null
    try {
        $tab = Invoke-RestMethod -Method Put -Uri "http://127.0.0.1:$($launch.Port)/json/new" -TimeoutSec 10
        $wsUrl = [string]$tab.webSocketDebuggerUrl
        if (-not $wsUrl) { throw 'Chrome did not return a DevTools WebSocket URL' }
        Open-CdpSocket -WebSocketUrl $wsUrl
        [void](Invoke-Cdp -Method 'Page.enable')
        [void](Invoke-Cdp -Method 'Runtime.enable')
        [void](Invoke-Cdp -Method 'Network.enable')
        [void](Invoke-Cdp -Method 'Page.navigate' -Params @{ url = ($baseUrl + '/admin/login') })

        $ready = $false
        for ($i = 0; $i -lt 60; $i++) {
            Start-Sleep -Milliseconds 500
            $stateJson = Invoke-JsExpression -Expression @'
JSON.stringify({
  ready: document.readyState,
  user: !!document.getElementById('username'),
  pass: !!document.getElementById('password'),
  ts: typeof window.turnstile,
  render: !!(window.turnstile && window.turnstile.render)
})
'@
            $state = $stateJson | ConvertFrom-Json
            if ($state.ready -eq 'complete' -and $state.user -and $state.pass) { $ready = $true; break }
        }
        if (-not $ready) { throw 'Qilan login page did not finish loading' }

        # If the persistent Chrome profile already holds a valid Qilan session,
        # the login page redirects away; check for that before submitting.
        $currentUrl = [string](Invoke-JsExpression -Expression 'location.href')
        if ($currentUrl -notmatch '/admin/login(?:[?#].*)?$') {
            Write-RefreshLog 'browser already has a Qilan session; using existing cookie'
        } else {
            $userLiteral = $Config.qilanUsername | ConvertTo-Json -Compress
            $passLiteral = $Config.qilanPassword | ConvertTo-Json -Compress
            $fillScript = @"
(() => {
  const setVal = (el, v) => {
    el.value = v;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  };
  setVal(document.getElementById('username'), $userLiteral);
  setVal(document.getElementById('password'), $passLiteral);
  document.getElementById('login-form').requestSubmit();
  return 'submitted';
})()
"@
            [void](Invoke-JsExpression -Expression $fillScript)

            $resubmitted = $false
            $loggedIn = $false
            for ($i = 0; $i -lt 60; $i++) {
                Start-Sleep -Milliseconds 1500
                $statusJson = Invoke-JsExpression -Expression @'
JSON.stringify({
  url: location.href,
  loginMsg: (document.getElementById('login-msg')?.innerText || ''),
  capMsg: (document.getElementById('captcha-msg')?.innerText || ''),
  tokenLen: (function () {
    try {
      if (!window.turnstile || typeof turnstileWidgetId === 'undefined' || turnstileWidgetId === null) return 0;
      return (window.turnstile.getResponse(turnstileWidgetId) || '').length;
    } catch (e) { return -1; }
  })()
})
'@
                $status = $statusJson | ConvertFrom-Json
                if ($status.url -and ($status.url -notmatch '/admin/login(?:[?#].*)?$')) {
                    $loggedIn = $true
                    break
                }
                if ($status.loginMsg -match 'invalid|incorrect|wrong|failed|错误|失败') {
                    throw ("Qilan login rejected: " + $status.loginMsg)
                }
                if (-not $resubmitted -and $status.tokenLen -gt 0) {
                    $resubmitted = $true
                    [void](Invoke-JsExpression -Expression "document.getElementById('login-form').requestSubmit(); 'submitted'")
                }
            }
            if (-not $loggedIn) { throw 'Qilan login did not redirect after submitting credentials' }
        }

        $allCookies = Invoke-Cdp -Method 'Network.getAllCookies'
        $sessionCookie = $allCookies.cookies | Where-Object {
            $_.name -eq 'session' -and ([string]$_.domain -match 'qilan\.de')
        } | Sort-Object expires -Descending | Select-Object -First 1
        if (-not $sessionCookie -or [string]::IsNullOrWhiteSpace([string]$sessionCookie.value)) {
            throw 'Qilan login did not produce a session cookie'
        }
        $expires = [double]$sessionCookie.expires
        if ($expires -le 0) {
            $expires = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() + 21600
        }
        return [pscustomobject]@{
            Session = [string]$sessionCookie.value
            ExpiresAt = [long][Math]::Floor($expires)
            Source = 'chrome-login'
        }
    } finally {
        Close-CdpSocket
        if ($tab -and $launch.Port) {
            try { Invoke-RestMethod -Uri "http://127.0.0.1:$($launch.Port)/json/close/$($tab.id)" -TimeoutSec 3 | Out-Null } catch { }
        }
        try { & taskkill.exe /PID $launch.Process.Id /T /F *> $null } catch { }
        Stop-ChromeForProfile -ProfileDir $profileDir
    }
}

function Push-NodeListSession {
    param($Config, [string]$Session)
    $apiBase = ([string]$Config.apiBaseUrl).TrimEnd('/')
    $web = New-Object Microsoft.PowerShell.Commands.WebRequestSession
    $loginBody = @{ username = [string]$Config.apiUsername; password = [string]$Config.apiPassword } | ConvertTo-Json -Compress
    $login = Invoke-RestMethod -Method Post -Uri ($apiBase + '/api/auth/login') -Headers @{ 'X-Node-Explorer' = '1' } -ContentType 'application/json' -Body $loginBody -WebSession $web -TimeoutSec 30
    if (-not $login.authenticated) { throw 'node_list admin login failed' }
    $setBody = @{ session = $Session } | ConvertTo-Json -Compress
    $saved = Invoke-RestMethod -Method Post -Uri ($apiBase + '/api/settings/qilan') -Headers @{ 'X-Node-Explorer' = '1' } -ContentType 'application/json' -Body $setBody -WebSession $web -TimeoutSec 30
    if (-not $saved.configured) { throw 'node_list did not confirm Qilan session settings' }
    return $saved
}

try {
    if (-not (Test-Path -LiteralPath $ConfigPath)) {
        throw "Config file not found: $ConfigPath"
    }
    $config = Read-JsonFile -Path $ConfigPath
    if (-not $config.qilanUsername -or -not $config.qilanPassword) { throw 'Qilan username/password missing from config' }
    if (-not $SkipPush -and (-not $config.apiBaseUrl -or -not $config.apiUsername -or -not $config.apiPassword)) {
        throw 'node_list API credentials missing from config'
    }
    $stateDir = Split-Path -Parent $ConfigPath
    $statePath = Join-Path $stateDir 'state.json'
    $script:LogPath = Join-Path $stateDir 'refresh.log'
    $script:ChromePath = [string]$config.chromePath
    if (-not $script:ChromePath) {
        $script:ChromePath = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
    }
    $script:ChromeProfile = [string]$config.chromeProfileDir
    if (-not $script:ChromeProfile) {
        $script:ChromeProfile = Join-Path $stateDir 'chrome-profile'
    }
    $qilanBase = ([string]$config.qilanBaseUrl).TrimEnd('/')
    if (-not $qilanBase) { $qilanBase = 'https://www.qilan.de' }

    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $cached = $null
    if (Test-Path -LiteralPath $statePath) {
        try { $cached = Read-JsonFile -Path $statePath } catch { $cached = $null }
    }

    $chosen = $null
    $needLogin = $true
    if ($ForceLogin) {
        Write-RefreshLog 'force login requested'
    } elseif ($cached -and $cached.session -and ($cached.expiresAt -gt ($now + 21600))) {
        $check = Test-QilanSession -Session ([string]$cached.session) -BaseUrl $qilanBase
        if ($check.Valid) {
            Write-RefreshLog "cached Qilan session is valid; expires in $([Math]::Round(($cached.expiresAt - $now) / 3600, 1))h"
            $chosen = [pscustomobject]@{
                Session = [string]$cached.session
                ExpiresAt = [long]$cached.expiresAt
                Source = 'cache'
            }
            $needLogin = $false
        } elseif ($check.Authoritative) {
            Write-RefreshLog "cached Qilan session rejected ($($check.Detail)); logging in again"
        } else {
            Write-RefreshLog "could not verify cached Qilan session ($($check.Detail)); keeping cached cookie if push succeeds"
            $chosen = [pscustomobject]@{
                Session = [string]$cached.session
                ExpiresAt = [long]$cached.expiresAt
                Source = 'cache-unverified'
            }
            $needLogin = $false
        }
    }

    if ($needLogin) {
        Write-RefreshLog 'starting Chrome login for Qilan'
        $chosen = Login-QilanWithChrome -Config $config
        Write-RefreshLog ("Chrome login succeeded; session length={0}, expires in {1}h" -f $chosen.Session.Length, [Math]::Round(($chosen.ExpiresAt - $now) / 3600, 1))
    }

    $state = [ordered]@{
        session = $chosen.Session
        expiresAt = $chosen.ExpiresAt
        updatedAt = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        source = $chosen.Source
    }
    Write-JsonPrivate -Path $statePath -Object $state

    if (-not $SkipPush) {
        $saved = Push-NodeListSession -Config $config -Session $chosen.Session
        Write-RefreshLog ("pushed Qilan session to node_list ({0}, updatedAt={1})" -f $chosen.Source, $saved.updatedAt)
    } else {
        Write-RefreshLog ("skip push requested ({0})" -f $chosen.Source)
    }
    exit 0
} catch {
    Write-RefreshLog ("ERROR: " + $_.Exception.Message)
    exit 1
}