using System.Collections;
using System.Management.Automation;

namespace FastFs.PowerShell;

// The raw-argument entry point owns the caller's ErrorVariable collection.
public sealed class FastFsErrorVariable(ArrayList records)
{
    internal void Add(ErrorRecord record) => records.Add(record);
}
