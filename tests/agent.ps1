$ErrorActionPreference = 'Stop'
$folder = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
try {
    foreach ($file in Get-ChildItem "$PSScriptRoot/../windows/*.ps1") {
        $errors=$null
        $null=[System.Management.Automation.Language.Parser]::ParseFile($file.FullName,[ref]$null,[ref]$errors)
        if ($errors) { throw $errors }
    }
    & "$PSScriptRoot/New-TestAgent.ps1" $folder 'http://localhost' 'unused'
    # A successful request stays latched through loss of contact until power returns.
    $samples = [Collections.Queue]::new([object[]]@(
        @{power='online';      action='shutdown'; count=0}
        @{power='on_battery';  action='dry_run';  count=0}
        @{power='on_battery';  action='shutdown'; count=1}
        @{power='unknown';     action='idle';     count=1}
        @{power='on_battery';  action='shutdown'; count=1}
        @{power='online';      action='idle';     count=1}
        @{power='low_battery'; action='shutdown'; count=2}
    ))
    function Invoke-RestMethod {
        $sample = $samples.Peek()
        if ($sample.power -eq 'unknown') { throw 'Offline' }
        return [pscustomobject]@{power=$sample.power;action=$sample.action}
    }
    function Start-Sleep {
        $value = Get-Content -LiteralPath "$folder/state.json" -Raw | ConvertFrom-Json
        $sample = $samples.Dequeue()
        if (!$value.updated_at -or $value.power -ne $sample.power -or $value.action -ne $sample.action) {
            throw "Unexpected state: $value"
        }
        $requests = @()
        if (Test-Path -LiteralPath "$folder/requests.txt") {
            $requests = @(Get-Content -LiteralPath "$folder/requests.txt")
        }
        if ($requests.Count -ne $sample.count -or ($requests -ne '/s /t 0')) {
            throw "Unexpected shutdown requests for $value : $requests"
        }
        if (!$samples.Count) { throw 'End of samples' }
    }
    try { & "$folder/Agent.ps1" } catch {
        if ($_.Exception.Message -ne 'End of samples') { throw }
    }
    if ($samples.Count) { throw 'Agent exited before the final sample' }
} finally {
    Remove-Item -Recurse -Force -LiteralPath $folder
}
