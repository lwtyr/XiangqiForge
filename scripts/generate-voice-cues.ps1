param(
    [Parameter(Mandatory = $true)]
    [string] $OutputDirectory,
    [string] $Ffmpeg = 'ffmpeg'
)

# Build-time only. The finished app embeds the WAV files and uses no TTS service.
$ErrorActionPreference = 'Stop'
$ffmpegCommand = Get-Command $Ffmpeg -ErrorAction Stop
if (Test-Path -LiteralPath $OutputDirectory) {
    if (Get-ChildItem -LiteralPath $OutputDirectory -Force | Select-Object -First 1) {
        throw 'Choose a new or empty output directory; existing assets are never overwritten.'
    }
} else {
    $null = New-Item -ItemType Directory -Path $OutputDirectory
}
$OutputDirectory = (Resolve-Path -LiteralPath $OutputDirectory).Path

Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Media.SpeechSynthesis.SpeechSynthesizer, Windows.Media.SpeechSynthesis, ContentType = WindowsRuntime]
$null = [Windows.Media.SpeechSynthesis.SpeechSynthesisStream, Windows.Media.SpeechSynthesis, ContentType = WindowsRuntime]
$null = [Windows.Storage.Streams.DataReader, Windows.Storage.Streams, ContentType = WindowsRuntime]
$awaitMethod = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
} | Select-Object -First 1

function Wait-WinRt($Operation, [Type] $ResultType) {
    $task = $awaitMethod.MakeGenericMethod($ResultType).Invoke($null, @($Operation))
    $task.GetAwaiter().GetResult()
}

function Close-OwnedResource($Resource) {
    if ($null -ne $Resource) {
        try {
            $Resource.Dispose()
        } catch {
            Write-Warning ('Could not release an audio resource: ' + $_.Exception.Message)
        }
    }
}

function Remove-OwnedPath([string] $Path) {
    try {
        if (Test-Path -LiteralPath $Path) {
            Remove-Item -LiteralPath $Path -ErrorAction Stop
        }
    } catch {
        Write-Warning ('Could not remove temporary audio data: ' + $_.Exception.Message)
    }
}

$voice = [Windows.Media.SpeechSynthesis.SpeechSynthesizer]::AllVoices |
    Where-Object { $_.DisplayName -eq 'Microsoft Kangkang' -and $_.Language -eq 'zh-CN' } |
    Select-Object -First 1
if ($null -eq $voice) {
    throw 'Install the offline Microsoft Kangkang zh-CN voice before regenerating assets.'
}

# Unicode code points keep this script compatible with Windows PowerShell 5.1.
$phrases = @{
    capture = [string][char]0x5403
    check = [string][char]0x5c06 + [char]0x519b
}
$synthesizer = $null
$staging = $null
try {
    $synthesizer = [Windows.Media.SpeechSynthesis.SpeechSynthesizer]::new()
    $synthesizer.Voice = $voice
    $sourceDirectory = Join-Path $OutputDirectory ('.source-' + [guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Path $sourceDirectory
    $staging = $sourceDirectory
    foreach ($cue in @('capture', 'check')) {
        $ssml = '<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" xml:lang="zh-CN"><prosody rate="+8%" pitch="-8%" volume="x-loud"><emphasis level="strong">' + $phrases[$cue] + '!</emphasis></prosody></speak>'
        $stream = Wait-WinRt ($synthesizer.SynthesizeSsmlToStreamAsync($ssml)) ([Windows.Media.SpeechSynthesis.SpeechSynthesisStream])
        $source = Join-Path $staging ($cue + '.wav')
        try {
            $reader = [Windows.Storage.Streams.DataReader]::new($stream)
            try {
                $size = [uint32] $stream.Size
                $null = Wait-WinRt ($reader.LoadAsync($size)) ([uint32])
                $bytes = New-Object byte[] $size
                $reader.ReadBytes($bytes)
                [System.IO.File]::WriteAllBytes($source, $bytes)
            } finally {
                Close-OwnedResource $reader
            }
        } finally {
            Close-OwnedResource $stream
        }

        # Trim only the ends, preserving quiet consonants and pauses between words.
        # Presence EQ and light compression emphasize the call without hard clipping.
        $trim = 'silenceremove=start_periods=1:start_threshold=-50dB:start_silence=0.025'
        $filter = $trim + ',areverse,' + $trim + ',areverse,' +
            'highpass=f=75,equalizer=f=170:t=q:w=0.8:g=2,' +
            'equalizer=f=2400:t=q:w=0.9:g=2.5,' +
            'acompressor=threshold=0.18:ratio=2.2:attack=4:release=65:makeup=1.4,' +
            'alimiter=limit=0.86:level=false:attack=1:release=35:latency=true,' +
            'afade=t=in:d=0.002,areverse,afade=t=in:d=0.010,areverse'
        $destination = Join-Path $OutputDirectory ($cue + '.wav')
        & $ffmpegCommand.Source -hide_banner -loglevel error -nostdin -n -i $source `
            -af $filter -ar 22050 -ac 1 -c:a pcm_s16le -map_metadata -1 -bitexact $destination
        if ($LASTEXITCODE -ne 0) {
            throw ('Audio processing failed for ' + $cue + '.')
        }
        [pscustomobject]@{ Cue = $cue; Voice = $voice.DisplayName; Path = $destination }
    }
} finally {
    Close-OwnedResource $synthesizer
    # Only these source files belong to this invocation.
    if ($null -ne $staging) {
        foreach ($cue in @('capture', 'check')) {
            Remove-OwnedPath (Join-Path $staging ($cue + '.wav'))
        }
        Remove-OwnedPath $staging
    }
}
