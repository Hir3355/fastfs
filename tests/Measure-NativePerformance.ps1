param(
    [Parameter(Mandatory)][string]$Baseline,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$OutputPath,
    [int]$Samples = 15,
    [string]$Scenario = '*'
)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Text;
using System.Runtime.InteropServices;
public sealed class NativePerformance {
    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    private delegate int Callback(IntPtr data, UIntPtr length, IntPtr context);
    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    private delegate int Execute(byte[] request, UIntPtr length, Callback callback, IntPtr context);
    private readonly Execute execute;
    private readonly Callback callback;
    public long Records { get; private set; }
    public NativePerformance(string path) {
        var library = NativeLibrary.Load(path);
        execute = Marshal.GetDelegateForFunctionPointer<Execute>(NativeLibrary.GetExport(library, "fastfs_execute_v2"));
        callback = Receive;
    }
    private int Receive(IntPtr data, UIntPtr length, IntPtr context) {
        var kind = Marshal.ReadByte(data);
        Records += kind == 1 || kind == 2 ? (uint)Marshal.ReadInt32(data, 1) : 1;
        return 0;
    }
    public int Run(byte[] request) {
        Records = 0;
        return execute(request, (UIntPtr)request.Length, callback, IntPtr.Zero);
    }
    public static byte[] Request(string[] args) {
        using var stream = new MemoryStream();
        using var writer = new BinaryWriter(stream);
        writer.Write(Encoding.ASCII.GetBytes("FFS1"));
        writer.Write(args.Length);
        foreach (var arg in args) {
            var bytes = Encoding.UTF8.GetBytes(arg);
            writer.Write(bytes.Length);
            writer.Write(bytes);
        }
        return stream.ToArray();
    }
}
'@
$old = [NativePerformance]::new((Resolve-Path $Baseline).Path)
$new = [NativePerformance]::new((Resolve-Path $Candidate).Path)
$fixture = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\target\performance-20260905\fixture'))
$large = Join-Path $fixture 'large.txt'
$small = Join-Path $fixture 'small.txt'
$tree = Join-Path $fixture 'tree'
$cases = [ordered]@{
    'ls-2000' = @('ls', (Join-Path $fixture 'flat'))
    'ls-recursive' = @('ls', '-R', $tree)
    'find-filtered' = @('find', $tree, '-name', '*.txt', '-type', 'f')
    'find-missing' = @('find', $tree, '-name', '*missing*')
    'touch-one' = @('touch', (Join-Path $fixture 'touch\touch-0.txt'))
    'touch-500' = @('touch') + @(0..499 | ForEach-Object { Join-Path $fixture "touch\touch-$_.txt" })
    'cat-small' = @('cat', $small)
    'cat-5mb' = @('cat', $large)
    'sed-early' = @('sed', '-n', '10,20p', $large)
    'sed-late' = @('sed', '-n', '19000,19020p', $large)
    'sed-million-lines' = @('sed', '-n', '990000,990020p', (Join-Path $fixture 'short-lines.txt'))
    'rg-small' = @('rg', '-n', 'line-[579]0', $small)
    'rg-fixed' = @('rg', '-n', '-F', 'needle', $large)
    'rg-regex' = @('rg', '-n', 'line-[0-9]+ needle', $large)
    'rg-files' = @('rg', '-l', 'needle', $tree)
    'rg-tree' = @('rg', '-n', '-C', '1', 'needle|missing', $tree)
    'rg-tree-regex' = @('rg', '-n', 'needle-[0-9]+-[0-9]+', $tree)
    'rg-missing' = @('rg', '-F', 'does-not-exist', $tree)
}
$results = foreach ($name in $cases.Keys) {
    if ($name -notlike $Scenario) { continue }
    $request = [NativePerformance]::Request([string[]]$cases[$name])
    foreach ($runner in @($old, $new)) {
        for ($i = 0; $i -lt 4; $i++) {
            if ($runner.Run($request) -ne 0) { throw "$name failed" }
        }
    }
    if ($old.Records -ne $new.Records) { throw "$name record count mismatch" }
    $times = @([Collections.Generic.List[double]]::new(), [Collections.Generic.List[double]]::new())
    for ($i = 0; $i -lt $Samples; $i++) {
        foreach ($index in $(if ($i % 2) { @(1, 0) } else { @(0, 1) })) {
            $runner = @($old, $new)[$index]
            $watch = [Diagnostics.Stopwatch]::StartNew()
            $code = $runner.Run($request)
            $watch.Stop()
            if ($code -ne 0) { throw "$name failed: $code" }
            $times[$index].Add($watch.Elapsed.TotalMilliseconds)
        }
    }
    $middle = [int][Math]::Floor($Samples / 2)
    $a = @($times[0] | Sort-Object)[$middle]
    $b = @($times[1] | Sort-Object)[$middle]
    Write-Host ('{0,-22} {1,9:F3} -> {2,9:F3} ms ({3:F2}x)' -f $name, $a, $b, ($a / $b))
    [pscustomobject]@{ Scenario = $name; BaselineMs = $a; CandidateMs = $b; Speedup = $a / $b; BaselineSamples = @($times[0]); CandidateSamples = @($times[1]) }
}
$results | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputPath -Encoding utf8NoBOM
