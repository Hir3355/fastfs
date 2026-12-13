@{
    RootModule = 'FastFs.psm1'
    NestedModules = @('FastFs.PowerShell.dll')
    ModuleVersion = '0.9.1'
    GUID = 'd44bd8c8-2398-4bf4-9f57-aaf3d850bb72'
    Author = 'FastFs contributors'
    CompanyName = 'Community'
    Copyright = '(c) FastFs contributors. MIT License.'
    Description = 'Rust 製の高速ファイルシステム操作を PowerShell から直接呼び出します。'
    PowerShellVersion = '7.6'
    CompatiblePSEditions = @('Core')
    CmdletsToExport = @('Invoke-FastFs', 'Select-FastFsHead')
    FunctionsToExport = @('fastfs')
    AliasesToExport = @('head')
    VariablesToExport = @()
    PrivateData = @{
        PSData = @{
            Tags = @('filesystem', 'search', 'regex', 'rust', 'windows')
        }
    }
}
