//! Que Windows abra las carpetas y Win+E con esta aplicacion, y como volver atras.
//!
//! Solo toca valores de `HKEY_CURRENT_USER\Software\Classes`. Antes de cambiar nada guarda los
//! que hubiera, byte a byte, junto con un guion que los repone sin necesitar la aplicacion.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows_registry::{CURRENT_USER, Key, Type, Value};

const CLASSES: &str = r"Software\Classes";
const BACKUP: &str = "gestor-previo.json";
const SCRIPT: &str = "restaurar-gestor.ps1";
const LAUNCHER: &str = "restaurar-gestor.cmd";
/// Lo que lee Windows para saber quien abre una carpeta.
const OPEN_FOLDER: &str = r"Folder\shell\open\command";
const WIN_E: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Raw {
    kind: u32,
    bytes: Vec<u8>,
}

impl From<&Value> for Raw {
    fn from(value: &Value) -> Self {
        Self {
            kind: value.ty().into(),
            bytes: value.to_vec(),
        }
    }
}

/// Que falte algo no es un error.
fn found<T>(result: windows::core::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(None),
        Err(e) => Err(failed(e)),
    }
}

impl Raw {
    fn text(text: &str) -> Self {
        let wide = text.encode_utf16().chain([0]);
        Self {
            kind: 1,
            bytes: wide.flat_map(u16::to_le_bytes).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    key: String,
    name: String,
    before: Option<Raw>,
    ours: Raw,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Backup {
    values: Vec<Saved>,
    /// Claves que no existian, de la mas profunda a la menos.
    created: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Manager {
    Ours,
    Windows,
    /// Otro programa. `installed` es falso si ya no esta en el disco.
    Other {
        program: String,
        installed: bool,
    },
}

pub struct Integration {
    classes: Key,
    folder: PathBuf,
    exe: PathBuf,
    /// Falso en las pruebas, que usan un registro aparte.
    real: bool,
}

fn failed(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0 & 0xFFFF)
}

impl Integration {
    /// `folder` es donde se guarda la copia.
    pub fn new(folder: PathBuf) -> io::Result<Self> {
        Ok(Self {
            classes: CURRENT_USER.create(CLASSES).map_err(failed)?,
            folder,
            exe: std::env::current_exe()?,
            real: true,
        })
    }

    fn ours(&self) -> Vec<(&'static str, &'static str, Raw)> {
        let exe = format!("\"{}\"", self.exe.display());
        let with_path = Raw::text(&format!("{exe} \"%1\""));
        // Vacio: anula el mecanismo interno del Explorador, que tendria prioridad.
        let (delegate, none) = ("DelegateExecute", Raw::text(""));
        vec![
            (r"Directory\shell", "", Raw::text("open")),
            (r"Directory\shell\open\command", "", with_path.clone()),
            (OPEN_FOLDER, "", with_path.clone()),
            (OPEN_FOLDER, delegate, none.clone()),
            (r"Folder\shell\explore\command", "", with_path),
            (r"Folder\shell\explore\command", delegate, none.clone()),
            (WIN_E, "", Raw::text(&exe)),
            (WIN_E, delegate, none),
        ]
    }

    fn key(&self, path: &str) -> io::Result<Option<Key>> {
        found(self.classes.open(path))
    }

    /// `None` solo si no existe: confundir otro fallo con eso haria perder el valor original.
    fn read(&self, key: &str, name: &str) -> io::Result<Option<Raw>> {
        let Some(key) = self.key(key)? else {
            return Ok(None);
        };
        Ok(found(key.get_value(name))?.map(|value| Raw::from(&value)))
    }

    fn write(&self, key: &str, name: &str, value: &Raw) -> io::Result<()> {
        let key = self.classes.create(key).map_err(failed)?;
        key.set_bytes(name, Type::from(value.kind), &value.bytes)
            .map_err(failed)
    }

    pub fn manager(&self) -> io::Result<Manager> {
        let commands = [self.read(OPEN_FOLDER, "")?, self.read(WIN_E, "")?];
        let Some(value) = commands.into_iter().flatten().next() else {
            return Ok(Manager::Windows);
        };
        let command: Vec<u16> = value
            .bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|&c| c != 0)
            .collect();
        let command = String::from_utf16_lossy(&command);
        let program = match command.strip_prefix('"') {
            Some(rest) => rest.split('"').next().unwrap_or_default(),
            None => command.split(' ').next().unwrap_or_default(),
        };
        if Path::new(program) == self.exe {
            return Ok(Manager::Ours);
        }
        Ok(Manager::Other {
            installed: Path::new(program).exists(),
            program: program.into(),
        })
    }

    fn backup(&self) -> Option<Backup> {
        let text = std::fs::read(self.folder.join(BACKUP)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    pub fn can_restore(&self) -> bool {
        self.backup().is_some()
    }

    fn take_backup(&self) -> io::Result<Backup> {
        let mut created: Vec<String> = Vec::new();
        let mut values = Vec::new();
        for (key, name, ours) in self.ours() {
            values.push(Saved {
                before: self.read(key, name)?,
                key: key.into(),
                name: name.into(),
                ours,
            });
            let mut path = key;
            loop {
                if self.key(path)?.is_none() && !created.iter().any(|c| c == path) {
                    created.push(path.into());
                }
                match path.rsplit_once('\\') {
                    Some((parent, _)) => path = parent,
                    None => break,
                }
            }
        }
        created.sort_by_key(|k| std::cmp::Reverse(k.matches('\\').count()));
        Ok(Backup { values, created })
    }

    /// Pasa a abrir las carpetas y Win+E. Si algo falla, lo deja como estaba.
    pub fn enable(&self) -> io::Result<()> {
        // Con una copia ya hecha, la buena es esa: la de ahora podria contener lo nuestro.
        let backup = match self.backup() {
            Some(mut backup) => {
                for (saved, (_, _, ours)) in backup.values.iter_mut().zip(self.ours()) {
                    saved.ours = ours;
                }
                backup
            }
            None => self.take_backup()?,
        };
        std::fs::create_dir_all(&self.folder)?;
        std::fs::write(
            self.folder.join(BACKUP),
            serde_json::to_vec_pretty(&backup)?,
        )?;
        std::fs::write(self.folder.join(SCRIPT), script(&backup))?;
        std::fs::write(self.folder.join(LAUNCHER), LAUNCHER_TEXT)?;
        for saved in &backup.values {
            if let Err(error) = self.write(&saved.key, &saved.name, &saved.ours) {
                self.restore()?;
                return Err(error);
            }
        }
        self.notify();
        Ok(())
    }

    /// Repone lo que habia. Lo que otro programa haya cambiado despues, se respeta.
    pub fn restore(&self) -> io::Result<()> {
        let backup = self
            .backup()
            .ok_or_else(|| io::Error::other("no hay copia de los valores anteriores"))?;
        for saved in &backup.values {
            if self.read(&saved.key, &saved.name)?.as_ref() != Some(&saved.ours) {
                continue;
            }
            match &saved.before {
                Some(before) => self.write(&saved.key, &saved.name, before)?,
                None => {
                    let key = self.classes.options().read().write().open(&saved.key);
                    key.and_then(|k| k.remove_value(&saved.name))
                        .map_err(failed)?;
                }
            }
        }
        for path in &backup.created {
            let Some(key) = self.key(path)? else {
                continue;
            };
            let empty = |key: &Key| -> windows::core::Result<bool> {
                Ok(key.keys()?.next().is_none() && key.values()?.next().is_none())
            };
            if empty(&key).map_err(failed)? {
                drop(key);
                self.classes.remove_tree(path).map_err(failed)?;
            }
        }
        for file in [BACKUP, SCRIPT, LAUNCHER] {
            std::fs::remove_file(self.folder.join(file))?;
        }
        self.notify();
        Ok(())
    }

    fn notify(&self) {
        if self.real {
            // SAFETY: solo avisa de que cambiaron las asociaciones.
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        }
    }
}

const LAUNCHER_TEXT: &str = "@echo off\r\n\
powershell -NoProfile -ExecutionPolicy Bypass -File \"%~dp0restaurar-gestor.ps1\"\r\n\
pause\r\n";

/// Guion de PowerShell que hace lo mismo que [`Integration::restore`], sin esta aplicacion.
fn script(backup: &Backup) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let hex = |raw: &Raw| {
        let digits: String = raw.bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!("'{digits}'")
    };
    let mut out = String::from("\u{feff}");
    out.push_str(SCRIPT_HEAD);
    for saved in &backup.values {
        let (kind, before) = match &saved.before {
            Some(raw) => (raw.kind, hex(raw)),
            None => (0, "$null".into()),
        };
        out += &format!(
            "Reponer {} {} {kind} {before} {}\n",
            quote(&saved.key),
            quote(&saved.name),
            hex(&saved.ours)
        );
    }
    for path in &backup.created {
        out += &format!("QuitarSiVacia {}\n", quote(path));
    }
    out.push_str("Write-Host 'Listo: las carpetas vuelven a abrirse como antes.'\n");
    out.replace('\n', "\r\n")
}

const SCRIPT_HEAD: &str = r#"# Devuelve a Windows el programa que abria las carpetas antes de rexplorer.
# Solo toca los valores que rexplorer cambio, y solo si siguen siendo los suyos.
param($Raiz = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Classes', $true))
$ErrorActionPreference = 'Stop'
Add-Type -Namespace Rx -Name Reg -MemberDefinition @'
[DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
public static extern int RegSetValueExW(Microsoft.Win32.SafeHandles.SafeRegistryHandle k, string n, int r, int t, byte[] d, int l);
[DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
public static extern int RegQueryValueExW(Microsoft.Win32.SafeHandles.SafeRegistryHandle k, string n, IntPtr r, out int t, byte[] d, ref int l);
'@
function Bytes($hex) {
    $b = New-Object byte[] ($hex.Length / 2)
    for ($i = 0; $i -lt $b.Length; $i++) { $b[$i] = [Convert]::ToByte($hex.Substring($i * 2, 2), 16) }
    , $b
}
function Reponer($clave, $nombre, $tipo, $antes, $nuestro) {
    $k = $Raiz.OpenSubKey($clave, $true)
    if (-not $k) { return }
    $t = 0; $l = 65536; $b = New-Object byte[] $l
    if ([Rx.Reg]::RegQueryValueExW($k.Handle, $nombre, [IntPtr]::Zero, [ref]$t, $b, [ref]$l) -ne 0) { return }
    $ahora = -join ($b[0..([Math]::Max($l, 1) - 1)] | ForEach-Object { $_.ToString('x2') })
    if ($ahora -ne $nuestro) { return }
    if ($null -eq $antes) { $k.DeleteValue($nombre, $false) }
    else {
        $d = Bytes $antes
        $e = [Rx.Reg]::RegSetValueExW($k.Handle, $nombre, 0, $tipo, $d, $d.Length)
        if ($e -ne 0) { throw "No se pudo escribir $clave (error $e)" }
    }
    $k.Close()
}
function QuitarSiVacia($clave) {
    $k = $Raiz.OpenSubKey($clave)
    if (-not $k) { return }
    $vacia = ($k.SubKeyCount -eq 0) -and ($k.ValueCount -eq 0)
    $k.Close()
    if ($vacia) { $Raiz.DeleteSubKey($clave) }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use windows::Win32::System::Registry::{HKEY, KEY_ALL_ACCESS, RegLoadAppKeyW};
    use windows::core::HSTRING;

    type Tree = BTreeMap<(String, String), Raw>;

    /// Un registro propio en un archivo temporal: el de Windows no se toca.
    fn hive(path: &Path) -> Key {
        let mut key = HKEY::default();
        // SAFETY: la ruta vive toda la llamada; la clave pasa a ser de `Key`.
        unsafe {
            let file = HSTRING::from(path.as_os_str());
            RegLoadAppKeyW(&file, &mut key, KEY_ALL_ACCESS.0, 0, None)
                .ok()
                .unwrap();
            Key::from_raw(key.0)
        }
    }

    fn dump(key: &Key, path: &str, out: &mut Tree) {
        // Las claves vacias tambien cuentan.
        out.insert((path.into(), "<clave>".into()), Raw::text(""));
        for (name, value) in key.values().unwrap() {
            out.insert((path.into(), name), Raw::from(&value));
        }
        for name in key.keys().unwrap() {
            dump(&key.open(&name).unwrap(), &format!("{path}\\{name}"), out);
        }
    }

    fn snapshot(key: &Key) -> Tree {
        let mut out = Tree::new();
        dump(key, "", &mut out);
        out
    }

    struct Fixture {
        integration: Integration,
        folder: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn fixture(name: &str) -> Fixture {
        let folder = std::env::temp_dir().join(format!("rx-gestor-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        Fixture {
            integration: Integration {
                classes: hive(&folder.join("registro.dat")),
                folder: folder.join("datos ñ"),
                exe: r"C:\Program Files\rexplorer\rexplorer.exe".into(),
                real: false,
            },
            folder,
        }
    }

    /// Como lo deja rustyfiles, con algo de otro programa y un tipo poco comun.
    fn with_another_manager(classes: &Key) {
        let command = r#""C:\otro\otro.exe" "%1""#;
        let write = |key: &str, name: &str, value: &str| {
            classes
                .create(key)
                .unwrap()
                .set_string(name, value)
                .unwrap()
        };
        write(r"Directory\shell", "", "open");
        write(r"Directory\shell\open\command", "", command);
        write(r"Directory\shell\VSCode\command", "", "code");
        write(OPEN_FOLDER, "DelegateExecute", "");
        let odd = classes.create(OPEN_FOLDER).unwrap();
        odd.set_expand_string("", command).unwrap();
        write(WIN_E, "", r"C:\otro\otro.exe");
        write(r"Drive\shell\algo", "x", "y");
    }

    #[test]
    fn restoring_leaves_the_registry_identical() {
        for other in [false, true] {
            let f = fixture(if other { "otro" } else { "limpio" });
            let i = &f.integration;
            if other {
                with_another_manager(&i.classes);
                assert_eq!(
                    i.manager().unwrap(),
                    Manager::Other {
                        program: r"C:\otro\otro.exe".into(),
                        installed: false
                    }
                );
            } else {
                assert_eq!(i.manager().unwrap(), Manager::Windows);
            }
            let before = snapshot(&i.classes);
            i.enable().unwrap();
            assert_eq!(i.manager().unwrap(), Manager::Ours);
            // Activarlo otra vez no debe estropear la copia.
            i.enable().unwrap();
            assert_ne!(snapshot(&i.classes), before);
            i.restore().unwrap();
            assert_eq!(snapshot(&i.classes), before);
            assert!(!i.can_restore() && i.restore().is_err());
        }
    }

    #[test]
    fn later_changes_by_others_are_respected() {
        let f = fixture("ajeno");
        let i = &f.integration;
        i.enable().unwrap();
        let folder = i.classes.create(OPEN_FOLDER).unwrap();
        folder.set_string("", r"C:\nuevo.exe").unwrap();
        i.classes.create(r"Directory\shell\Nuevo").unwrap();
        i.restore().unwrap();
        assert_eq!(folder.get_string("").unwrap(), r"C:\nuevo.exe");
        assert!(folder.get_string("DelegateExecute").is_err());
        assert!(i.classes.open(r"Directory\shell\Nuevo").is_ok());
        assert!(i.classes.open(r"Directory\shell\open").is_err());
        assert!(i.classes.open("CLSID").is_err());
    }

    /// El guion independiente, con el PowerShell de Windows y el registro de la prueba.
    #[test]
    fn the_script_restores_the_same() {
        for other in [false, true] {
            let mut f = fixture(if other { "guion-otro" } else { "guion" });
            if other {
                with_another_manager(&f.integration.classes);
            }
            let before = snapshot(&f.integration.classes);
            f.integration.enable().unwrap();
            let script = f.integration.folder.join(SCRIPT);
            // Un registro de aplicacion solo lo abre un proceso a la vez.
            let file = f.folder.join("registro.dat");
            f.integration.classes = CURRENT_USER.open("Software").unwrap();
            let wrapper = f.folder.join("prueba.ps1");
            let text = format!(
                r#"$ErrorActionPreference = 'Stop'
Add-Type -Namespace T -Name H -MemberDefinition '[DllImport("advapi32.dll", CharSet = CharSet.Unicode)] public static extern int RegLoadAppKeyW(string f, out IntPtr k, int s, int o, int r);'
$k = [IntPtr]::Zero
$e = [T.H]::RegLoadAppKeyW('{}', [ref]$k, 0xF003F, 0, 0)
if ($e -ne 0) {{ throw "colmena $e" }}
$h = New-Object Microsoft.Win32.SafeHandles.SafeRegistryHandle($k, $true)
& '{}' -Raiz ([Microsoft.Win32.RegistryKey]::FromHandle($h))
"#,
                file.display(),
                script.display()
            );
            std::fs::write(&wrapper, format!("\u{feff}{text}")).unwrap();
            let output = std::process::Command::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&wrapper)
                .output()
                .unwrap();
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{errors}");
            f.integration.classes = hive(&file);
            assert_eq!(snapshot(&f.integration.classes), before);
        }
    }
}
