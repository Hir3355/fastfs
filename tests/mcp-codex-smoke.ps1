[CmdletBinding()]
param([Parameter(Mandatory)][string]$CodexExe,
      [string]$FastFsExe = (Join-Path $PSScriptRoot '..\dist\FastFs\fastfs.exe'))
$ErrorActionPreference = 'Stop'
$sandbox = [IO.Directory]::CreateTempSubdirectory('fastfs-mcp-smoke-')
$start = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $CodexExe).Path)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$start.WorkingDirectory = $sandbox.FullName
$start.Environment['CODEX_HOME'] = $sandbox.FullName
$start.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
$start.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
foreach ($arg in @('app-server','-c',('mcp_servers.fastfs.command=' + (ConvertTo-Json (Resolve-Path $FastFsExe).Path -Compress)),
        '-c','mcp_servers.fastfs.args=["mcp"]')) { $start.ArgumentList.Add($arg) }
$proc = $null
try {
    [IO.File]::WriteAllText((Join-Path $sandbox.FullName 'fixture.txt'), "one`ntwo`n")
    $proc = [Diagnostics.Process]::Start($start)
    $stderr = $proc.StandardError.ReadToEndAsync()
    $id = 0
    function Send-Request($Method,$Params) {
        $script:id++
        $proc.StandardInput.WriteLine((@{jsonrpc='2.0';id=$script:id;method=$Method;params=$Params} | ConvertTo-Json -Depth 12 -Compress))
        $deadline = [DateTime]::UtcNow.AddSeconds(30)
        while ($true) {
            $left = [int]($deadline - [DateTime]::UtcNow).TotalMilliseconds
            if ($left -le 0) { throw "Timed out: $Method" }
            $read = $proc.StandardOutput.ReadLineAsync()
            if (!$read.Wait($left)) { throw "Timed out: $Method" }
            if ($null -eq $read.Result) { throw "Codex disconnected: $Method" }
            $msg = $read.Result | ConvertFrom-Json -Depth 30
            if ($msg.id -ne $script:id) { continue }
            if ($msg.error) { throw ($msg.error | ConvertTo-Json -Compress -Depth 5) }
            return $msg.result
        }
    }
    $null = Send-Request initialize @{clientInfo=@{name='fastfs-test';version='1'};capabilities=@{experimentalApi=$true}}
    $proc.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"initialized"}')
    $thread = Send-Request 'thread/start' @{cwd=$sandbox.FullName;ephemeral=$true;approvalPolicy='never'}
    $res = Send-Request 'mcpServer/tool/call' @{threadId=$thread.thread.id;server='fastfs';tool='sed';arguments=@{path=(Join-Path $sandbox.FullName 'fixture.txt'); range='2p'}}
    if ($res.isError -or $res.content[0].text -cne 'two') { throw 'MCP failed to return the selected line' }
    'Codex app-server: FastFs MCP sed returned the correct line.'
} finally {
    if ($proc) {
        $proc.StandardInput.Close()
        if (!$proc.WaitForExit(5000)) { $proc.Kill($true); $proc.WaitForExit() }
        $proc.Dispose()
    }
    # DirectoryInfo is the exact unique directory created above.
    for ($i = 0; $i -lt 20; $i++) {
        try {
            if ([IO.Directory]::Exists($sandbox.FullName)) { $sandbox.Delete($true) }
            break
        } catch [IO.IOException] {
            if ($i -eq 19) { throw }
            Start-Sleep -Milliseconds 100
        }
    }
}
