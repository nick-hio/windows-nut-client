$ErrorActionPreference = 'Stop'
$folder = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
New-Item -ItemType Directory $folder | Out-Null
try {
    foreach ($file in Get-ChildItem windows/*.ps1) {
        $errors=$null
        $null=[System.Management.Automation.Language.Parser]::ParseFile($file.FullName,[ref]$null,[ref]$errors)
        if ($errors) { throw $errors }
    }
    Copy-Item windows/Agent.ps1 $folder
    @{Endpoint='http://localhost'; StateDirectory=$folder; Token='unused'} |
        ConvertTo-Json | Set-Content (Join-Path $folder 'settings.json') -Encoding UTF8
    function Invoke-RestMethod {
        if ($sample -eq 'unknown') { throw 'Offline' }
        return [pscustomobject]@{power=$sample;action='dry_run'}
    }
    foreach ($sample in 'online','on_battery','unknown') {
        & (Join-Path $folder 'Agent.ps1') -Once
        $value = Get-Content (Join-Path $folder 'state.json') -Raw | ConvertFrom-Json
        if ($value.power -ne $sample -or !$value.updated_at) { throw "Incorrect state for $sample. Got $value" }
    }
} finally {
    Remove-Item -Recurse -Force -LiteralPath $folder
}
