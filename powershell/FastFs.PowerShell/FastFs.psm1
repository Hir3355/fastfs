# Intentionally a simple function: PowerShell's case-insensitive parameter
# binder must not conflate rg's -a/-A, -c/-C or consume -v as Verbose.
function fastfs {
    begin {
        $raw = [Collections.Generic.List[string]]::new()
        $common = @{}
        $expectValue = $false
        $optionsEnded = $false
        for ($i = 0; $i -lt $args.Count; $i++) {
            $token = [string]$args[$i]
            if ($optionsEnded -or $expectValue) {
                foreach ($value in $args[$i]) { $raw.Add([string]$value) }
                $expectValue = $false
                continue
            }
            if ($token -ceq '--') { $optionsEnded = $true; $raw.Add($token); continue }
            $commonName = switch ($token.ToLowerInvariant()) {
                '-erroraction' { 'ErrorAction' } '-ea' { 'ErrorAction' }
                '-errorvariable' { 'ErrorVariable' } '-ev' { 'ErrorVariable' }
                '-inputobject' { 'InputObject' }
            }
            if ($commonName) {
                if (++$i -ge $args.Count) { throw "Missing value for $token" }
                $common[$commonName] = $args[$i]
            } elseif ($token -ceq '-g' -or $token -ieq '-Glob') {
                if (++$i -ge $args.Count) { throw "Missing value for $token" }
                foreach ($glob in $args[$i]) { $raw.Add('-g'); $raw.Add([string]$glob) }
            } else {
                foreach ($value in $args[$i]) { $raw.Add([string]$value) }
                $expectValue = $token -cin @('-A','-B','-C','-m','-e','-f','-t','-T','-E','-r',
                    '--after-context','--before-context','--context','--max-count','--regexp','--file',
                    '--type','--type-not','--type-add','--encoding','--replace',
                    '-AfterContext','-BeforeContext','-Context','-MaxCount','-Pattern','-Name','-Type','-name','-type')
            }
        }
        $rawArguments = $raw.ToArray()
        if ($common.ContainsKey('ErrorVariable')) {
            $specification = [string]$common.ErrorVariable
            $append = $specification.StartsWith('+')
            $variableName = if ($append) { $specification.Substring(1) } else { $specification }
            $records = [Collections.ArrayList]::new()
            if ($append) {
                $existingVariable = Get-Variable -Name $variableName -Scope 1 -ErrorAction SilentlyContinue
                if ($null -ne $existingVariable) { foreach ($record in $existingVariable.Value) { $null = $records.Add($record) } }
            }
            Set-Variable -Name $variableName -Value $records -Scope 1
            $common.ProxyErrorVariable = [FastFs.PowerShell.FastFsErrorVariable]::new($records)
            $common.Remove('ErrorVariable')
        }
        $pipeline = { Invoke-FastFs -RawArguments $rawArguments @common }.GetSteppablePipeline($MyInvocation.CommandOrigin)
        $pipeline.Begin($MyInvocation.ExpectingInput, $ExecutionContext)
    }
    process { if ($MyInvocation.ExpectingInput) { $pipeline.Process($_) } }
    end { $pipeline.End() }
    clean { if ($null -ne $pipeline) { $pipeline.Clean() } }
}

Export-ModuleMember -Function fastfs -Cmdlet Invoke-FastFs, Select-FastFsHead -Alias head

# Keep the adapter in the calling session so ErrorVariable targets its caller.
[scriptblock].GetProperty('SessionStateInternal', [Reflection.BindingFlags]'Instance,NonPublic').SetValue(
    ${function:fastfs}, $null)
