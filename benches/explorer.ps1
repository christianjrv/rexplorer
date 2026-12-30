# Mide el Explorador de Windows como referencia, solo con datos de prueba.
#   powershell -ExecutionPolicy Bypass -File benches\explorer.ps1
# Abre una ventana del Explorador por repeticion y cierra unicamente las que abre.
param([string]$Data = (Join-Path $PSScriptRoot '..\target\testdata'), [int]$Repeats = 3)

$Data = (Resolve-Path $Data).Path
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, Microsoft.VisualBasic
$shell = New-Object -ComObject Shell.Application

function Find-Window([string]$Url) {
    foreach ($w in $shell.Windows()) { if ($w -and $w.LocationURL -eq $Url) { return $w } }
}

function Measure-Open([string]$Folder, [string]$CountPattern) {
    $url = ([Uri]$Folder).AbsoluteUri
    if (Find-Window $url) { throw "Ya hay una ventana abierta en $Folder; cierrala antes." }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Start-Process explorer.exe -ArgumentList "`"$Folder`""
    $window = $null
    while (-not $window -and $clock.Elapsed.TotalSeconds -lt 10) {
        $window = Find-Window $url
        if (-not $window) { Start-Sleep -Milliseconds 10 }
    }
    if (-not $window) { throw 'No aparecio ninguna ventana del Explorador: otro programa abre las carpetas.' }
    $shown = $clock.ElapsedMilliseconds
    $counted = $null
    try {
        # Completa cuando la barra de estado muestra el total de elementos.
        $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$window.HWND)
        $text = New-Object Windows.Automation.PropertyCondition(
            [Windows.Automation.AutomationElement]::ControlTypeProperty,
            [Windows.Automation.ControlType]::Text)
        $bar = New-Object Windows.Automation.PropertyCondition(
            [Windows.Automation.AutomationElement]::ControlTypeProperty,
            [Windows.Automation.ControlType]::StatusBar)
        while ($null -eq $counted -and $clock.Elapsed.TotalSeconds -lt 12) {
            foreach ($b in $root.FindAll('Descendants', $bar)) {
                foreach ($t in $b.FindAll('Descendants', $text)) {
                    if ($t.Current.Name -match $CountPattern) { $counted = $clock.ElapsedMilliseconds }
                }
            }
            if ($null -eq $counted) { Start-Sleep -Milliseconds 15 }
        }
    } finally { $window.Quit() }
    [pscustomobject]@{ Ventana = $shown; Completa = $counted }
}

'Abrir carpeta de 100.000 archivos (ms)'
# Con otro gestor predeterminado (p. ej. rustyfiles) el Explorador ni siquiera llega a abrirse.
$handler = (Get-ItemProperty 'Registry::HKEY_CLASSES_ROOT\Folder\shell\open\command').'(default)'
if ($handler -notmatch 'explorer\.exe') {
    "  no medible: las carpetas las abre $handler"
} else {
    1..$Repeats | ForEach-Object {
        Measure-Open (Join-Path $Data '100k') '^\s*100\D?000\b'
        Start-Sleep -Milliseconds 700
    } | Format-Table -AutoSize
}

'Copiar 10.000 archivos de 4 KB con el motor de Windows (s)'
$target = Join-Path $Data ('destino\copia-' + [guid]::NewGuid().ToString('N'))
$clock = [Diagnostics.Stopwatch]::StartNew()
[Microsoft.VisualBasic.FileIO.FileSystem]::CopyDirectory(
    (Join-Path $Data '10k'), $target, [Microsoft.VisualBasic.FileIO.UIOption]::AllDialogs)
'{0:N1}   ({1} archivos)' -f $clock.Elapsed.TotalSeconds, [IO.Directory]::GetFiles($target).Count
[IO.Directory]::Delete($target, $true)
