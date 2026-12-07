# Every WASAPI endpoint Windows knows about - enabled or not.
#
# WASAPI (and therefore the app) only enumerates endpoints that are enabled and
# plugged in: a disabled or unplugged interface never reaches a device picker.
# The registry keeps all of them, so this is where to look when an input seems
# missing, and it answers the "why is my mono microphone a stereo pair?" question
# directly - it prints the channel count and the layout Windows mixes at.
#
#   pwsh -File scripts/audio-endpoints.ps1
#   pwsh -File scripts/audio-endpoints.ps1 -Filter Audient
[CmdletBinding()]
param([string]$Filter = '')

$ErrorActionPreference = 'SilentlyContinue'

$roots = [ordered]@{
    'Capture (input)' = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture'
    'Render (output)' = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
}
$states = @{ 1 = 'ACTIVE'; 2 = 'DISABLED'; 4 = 'NOT PRESENT'; 8 = 'UNPLUGGED' }
$channels = @{
    0x1 = 'FL'; 0x2 = 'FR'; 0x4 = 'FC'; 0x8 = 'LFE'; 0x10 = 'BL'; 0x20 = 'BR'
    0x40 = 'FLC'; 0x80 = 'FRC'; 0x100 = 'BC'; 0x200 = 'SL'; 0x400 = 'SR'
}

# PKEY_AudioEngine_DeviceFormat is a WAVEFORMATEX(WAVE_FORMAT_EXTENSIBLE) behind an
# 8-byte header - the registry stores the property as a VT_BLOB, so the first byte
# is 0x41 and the audio structure starts at offset 8.
function ConvertFrom-DeviceFormat($bytes) {
    if ($null -eq $bytes -or $bytes -isnot [byte[]] -or $bytes.Length -lt 26) { return $null }
    $at = if ($bytes[0] -eq 0x41) { 8 } else { 0 }
    $tag = [BitConverter]::ToUInt16($bytes, $at)
    $count = [BitConverter]::ToUInt16($bytes, $at + 2)
    $rate = [BitConverter]::ToUInt32($bytes, $at + 4)
    $bits = [BitConverter]::ToUInt16($bytes, $at + 14)
    $valid = $bits
    $mask = 0
    if ($tag -eq 0xFFFE -and $bytes.Length -ge $at + 24) {
        $valid = [BitConverter]::ToUInt16($bytes, $at + 18)
        $mask = [BitConverter]::ToUInt32($bytes, $at + 20)
    }
    $layout = @($channels.Keys | Sort-Object | Where-Object { $mask -band $_ } |
            ForEach-Object { $channels[$_] }) -join '+'
    [pscustomobject]@{
        Channels = $count
        Rate     = $rate
        Depth    = if ($valid -ne $bits) { "$bits ($valid valid)" } else { "$bits" }
        Layout   = if ($layout) { $layout } else { '-' }
    }
}

foreach ($kind in $roots.Keys) {
    Write-Output ''
    Write-Output "=== $kind ==="
    $rows = foreach ($key in (Get-ChildItem -Path $roots[$kind])) {
        $props = Join-Path $key.PSPath 'Properties'
        $values = Get-ItemProperty -Path $props
        $name = $values.'{a45c254e-df1c-4efd-8020-67d146a850e0},2'
        $adapter = $values.'{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
        if ($Filter -and "$name $adapter" -notmatch $Filter) { continue }

        $state = [int](Get-ItemProperty -Path $key.PSPath).DeviceState -band 0xF
        $format = ConvertFrom-DeviceFormat $values.'{f19f064d-082c-4e27-bc73-6882a1bb8e4c},0'
        [pscustomobject]@{
            State    = if ($states.ContainsKey($state)) { $states[$state] } else { $state }
            Name     = $name
            Adapter  = $adapter
            Channels = $format.Channels
            Rate     = $format.Rate
            Bits     = $format.Depth
            Layout   = $format.Layout
        }
    }
    $rows | Sort-Object Adapter, Name | Format-Table -AutoSize -Wrap
}
