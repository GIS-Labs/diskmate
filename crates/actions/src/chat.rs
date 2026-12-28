//! Where WeChat, QQ and WeCom keep their files, and how to change that in
//! each program. diskmate does not move these itself: the programs have
//! their own setting for it, which also moves the files and keeps their
//! database consistent.
//!
//! Detection is best effort. It reads what the programs leave in the
//! registry and their configuration files, then checks the default
//! locations; only folders that exist are reported.

use std::fs;
use std::path::{Path, PathBuf};

use diskmate_rules::LocalizedText;

use crate::known_folder::{DriveKind, KnownFolder, KnownFolders};
use crate::migrate::lower;

/// A chat program diskmate gives storage guidance for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChatApp {
    WeChat,
    Qq,
    WeCom,
}

impl ChatApp {
    pub const ALL: [ChatApp; 3] = [ChatApp::WeChat, ChatApp::Qq, ChatApp::WeCom];

    /// Name to show.
    pub fn name(self) -> LocalizedText {
        let (zh, en) = match self {
            ChatApp::WeChat => ("微信", "WeChat"),
            ChatApp::Qq => ("QQ", "QQ"),
            ChatApp::WeCom => ("企业微信", "WeCom"),
        };
        text(zh, en)
    }

    /// How to move the files to another drive in the program's own
    /// settings.
    pub fn guide(self) -> LocalizedText {
        let (zh, en) = match self {
            ChatApp::WeChat => (
                "在微信左下角点「≡」→「设置」→「文件管理」（4.x 版叫「存储空间」）→「更改」，选其他盘上的文件夹。微信会自己搬移聊天记录和文件，然后重启。不要手动移动或删除原文件夹，否则聊天记录会丢失。",
                "In WeChat, click ≡ at the bottom left > Settings > Manage Files (Storage in version 4.x) > Change, and pick a folder on another drive. WeChat moves the chat history and files itself, then restarts. Do not move or delete the old folder by hand, or the chat history is lost.",
            ),
            ChatApp::Qq => (
                "在 QQ 主界面点「≡」→「设置」→「存储管理」，在「文件存储位置」处点「更改目录」（旧版在「文件管理」里选「自定义」），选其他盘上的文件夹，按提示重启 QQ。不要手动移动或删除原文件夹。",
                "In QQ, click ≡ > Settings > Storage, click Change next to the file storage location (older versions: File Management > Custom), pick a folder on another drive and restart QQ when asked. Do not move or delete the old folder by hand.",
            ),
            ChatApp::WeCom => (
                "在企业微信左上角点头像或「≡」→「设置」→「通用」→「文件存储」（部分版本叫「数据存储」）→「更改」，选其他盘上的文件夹，按提示重启企业微信。不要手动移动或删除原文件夹。",
                "In WeCom, click your avatar or ≡ > Settings > General > File storage (Data storage in some versions) > Change, pick a folder on another drive and restart WeCom when asked. Do not move or delete the old folder by hand.",
            ),
        };
        text(zh, en)
    }

    /// Program files that hold the data folder open while running.
    pub fn processes(self) -> &'static [&'static str] {
        match self {
            ChatApp::WeChat => &["WeChat.exe", "Weixin.exe"],
            ChatApp::Qq => &["QQ.exe"],
            ChatApp::WeCom => &["WXWork.exe"],
        }
    }
}

fn text(zh: &str, en: &str) -> LocalizedText {
    LocalizedText {
        zh: zh.into(),
        en: en.into(),
    }
}

/// Where one chat program keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatStorage {
    pub app: ChatApp,
    /// Data folders found (WeChat 3.x and 4.x use different ones); empty
    /// when the program is not installed or its folder was not found.
    pub locations: Vec<PathBuf>,
    /// Whether any of `locations` is on the system drive, so moving it
    /// would free space there.
    pub on_system_drive: bool,
}

/// Where WeChat, QQ and WeCom keep their files right now, in
/// [`ChatApp::ALL`] order. The Documents location comes from `folders`.
pub fn chat_storage(folders: &dyn KnownFolders) -> Vec<ChatStorage> {
    let probe = Probe {
        documents: folders.location(KnownFolder::Documents).ok(),
        appdata: std::env::var_os("APPDATA").map(PathBuf::from),
        public: std::env::var_os("PUBLIC").map(PathBuf::from),
        registry: &platform::user_registry_value,
    };
    ChatApp::ALL
        .into_iter()
        .map(|app| {
            let locations = detect(app, &probe);
            let on_system_drive = locations
                .iter()
                .any(|p| folders.drive_kind(p) == DriveKind::System);
            ChatStorage {
                app,
                locations,
                on_system_drive,
            }
        })
        .collect()
}

/// What detection looks at; tests fill it with temporary folders.
struct Probe<'a> {
    /// The user's Documents folder.
    documents: Option<PathBuf>,
    /// `%APPDATA%`.
    appdata: Option<PathBuf>,
    /// `%PUBLIC%` (`C:\Users\Public`).
    public: Option<PathBuf>,
    /// Reads a string value under `HKEY_CURRENT_USER`: `(key, value)`.
    registry: &'a dyn Fn(&str, &str) -> Option<String>,
}

/// Existing data folders of `app`, most specific first, without duplicates.
fn detect(app: ChatApp, probe: &Probe<'_>) -> Vec<PathBuf> {
    let docs = probe.documents.as_deref();
    let mut candidates: Vec<PathBuf> = Vec::new();
    match app {
        ChatApp::WeChat => {
            let setting =
                (probe.registry)(r"Software\Tencent\WeChat", "FileSavePath").or_else(|| {
                    let ini = probe
                        .appdata
                        .as_ref()?
                        .join(r"Tencent\WeChat\All Users\config\3ebffe94.ini");
                    read_text(&ini)
                });
            if let Some(setting) = setting {
                candidates.extend(wechat_folder(&setting, docs));
            }
            candidates.extend(docs.map(|d| d.join("WeChat Files")));
            // WeChat 4.x.
            candidates.extend(docs.map(|d| d.join("xwechat_files")));
        }
        ChatApp::Qq => {
            if let Some(ini) = probe
                .public
                .as_ref()
                .map(|p| p.join(r"Documents\Tencent\QQ\UserDataInfo.ini"))
                .and_then(|ini| read_text(&ini))
            {
                candidates.extend(qq_folder(&ini, docs));
            }
            candidates.extend(docs.map(|d| d.join("Tencent Files")));
        }
        ChatApp::WeCom => {
            if let Some(path) = (probe.registry)(r"Software\Tencent\WXWork", "DataLocationPath") {
                candidates.extend(inner_or_self(Path::new(path.trim()), "WXWork"));
            }
            candidates.extend(docs.map(|d| d.join("WXWork")));
        }
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for path in candidates {
        if path.is_absolute() && path.is_dir() && !found.iter().any(|f| lower(f) == lower(&path)) {
            found.push(path);
        }
    }
    found
}

/// WeChat 3.x's `FileSavePath`: `MyDocument:` for the Documents folder,
/// otherwise the folder that holds `WeChat Files`.
fn wechat_folder(setting: &str, documents: Option<&Path>) -> Option<PathBuf> {
    let setting = setting.trim().trim_matches('\0');
    if setting.is_empty() || setting.eq_ignore_ascii_case("MyDocument:") {
        return documents.map(|d| d.join("WeChat Files"));
    }
    Some(Path::new(setting).join("WeChat Files"))
}

/// QQ's `UserDataInfo.ini`: `UserDataSavePathType=2` with
/// `UserDataSavePath=<folder>` for a custom location; anything else means
/// the Documents folder.
fn qq_folder(ini: &str, documents: Option<&Path>) -> Option<PathBuf> {
    let value = |key: &str| {
        ini.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            k.trim()
                .eq_ignore_ascii_case(key)
                .then(|| v.trim().to_string())
        })
    };
    match (
        value("UserDataSavePathType").as_deref(),
        value("UserDataSavePath"),
    ) {
        (Some("2"), Some(path)) if !path.is_empty() => {
            inner_or_self(Path::new(&path), "Tencent Files")
        }
        _ => documents.map(|d| d.join("Tencent Files")),
    }
}

/// `<path>\<name>` when that exists, otherwise `path`: some programs store
/// the folder the user picked, others the data folder inside it.
fn inner_or_self(path: &Path, name: &str) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let inner = path.join(name);
    Some(if inner.is_dir() {
        inner
    } else {
        path.to_path_buf()
    })
}

/// A small text file, decoded leniently (these files may be UTF-16 or a
/// local code page; the paths that matter are usually ASCII).
fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let wide: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&wide));
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(windows)]
mod platform {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    pub(super) fn user_registry_value(key: &str, value: &str) -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(key)
            .ok()?
            .get_value::<String, _>(value)
            .ok()
    }
}

#[cfg(not(windows))]
mod platform {
    pub(super) fn user_registry_value(_key: &str, _value: &str) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_registry(_: &str, _: &str) -> Option<String> {
        None
    }

    #[test]
    fn wechat_setting() {
        let docs = Path::new("/home/me/Documents");
        assert_eq!(
            wechat_folder("MyDocument:", Some(docs)),
            Some(docs.join("WeChat Files"))
        );
        assert_eq!(
            wechat_folder("/data/chat", Some(docs)),
            Some(PathBuf::from("/data/chat/WeChat Files"))
        );
    }

    #[test]
    fn qq_setting() {
        let docs = Path::new("/home/me/Documents");
        let custom = "[UserDataSet]\r\nUserDataSavePathType=2\r\nUserDataSavePath=/data/qq\r\n";
        assert_eq!(
            qq_folder(custom, Some(docs)),
            Some(PathBuf::from("/data/qq"))
        );
        let default = "[UserDataSet]\nUserDataSavePathType=1\n";
        assert_eq!(
            qq_folder(default, Some(docs)),
            Some(docs.join("Tencent Files"))
        );
    }

    #[test]
    fn detects_custom_and_default_locations_that_exist() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("Documents");
        let custom = dir.path().join("D").join("chat");
        fs::create_dir_all(custom.join("WeChat Files")).unwrap();
        fs::create_dir_all(docs.join("xwechat_files")).unwrap();
        fs::create_dir_all(docs.join("Tencent Files")).unwrap();
        let wxwork = dir.path().join("wx");
        fs::create_dir_all(wxwork.join("WXWork")).unwrap();

        let custom_text = custom.to_string_lossy().into_owned();
        let wxwork_text = wxwork.to_string_lossy().into_owned();
        let registry = move |key: &str, value: &str| match (key, value) {
            (r"Software\Tencent\WeChat", "FileSavePath") => Some(custom_text.clone()),
            (r"Software\Tencent\WXWork", "DataLocationPath") => Some(wxwork_text.clone()),
            _ => None,
        };
        let probe = Probe {
            documents: Some(docs.clone()),
            appdata: None,
            public: None,
            registry: &registry,
        };
        assert_eq!(
            detect(ChatApp::WeChat, &probe),
            [custom.join("WeChat Files"), docs.join("xwechat_files")]
        );
        assert_eq!(detect(ChatApp::Qq, &probe), [docs.join("Tencent Files")]);
        assert_eq!(detect(ChatApp::WeCom, &probe), [wxwork.join("WXWork")]);
    }

    #[test]
    fn reads_the_wechat_config_file_and_the_qq_ini() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("Documents");
        let appdata = dir.path().join("AppData");
        let public = dir.path().join("Public");
        let wechat = dir.path().join("wechat-here");
        let qq = dir.path().join("qq-here");
        fs::create_dir_all(wechat.join("WeChat Files")).unwrap();
        fs::create_dir_all(&qq).unwrap();
        let ini = appdata.join(r"Tencent\WeChat\All Users\config\3ebffe94.ini");
        fs::create_dir_all(ini.parent().unwrap()).unwrap();
        fs::write(&ini, wechat.to_string_lossy().as_bytes()).unwrap();
        let qq_ini = public.join(r"Documents\Tencent\QQ\UserDataInfo.ini");
        fs::create_dir_all(qq_ini.parent().unwrap()).unwrap();
        fs::write(
            &qq_ini,
            format!(
                "[UserDataSet]\nUserDataSavePathType=2\nUserDataSavePath={}\n",
                qq.display()
            ),
        )
        .unwrap();

        let probe = Probe {
            documents: Some(docs),
            appdata: Some(appdata),
            public: Some(public),
            registry: &no_registry,
        };
        assert_eq!(
            detect(ChatApp::WeChat, &probe),
            [wechat.join("WeChat Files")]
        );
        assert_eq!(detect(ChatApp::Qq, &probe), [qq]);
        assert!(detect(ChatApp::WeCom, &probe).is_empty());
    }

    #[test]
    fn every_app_has_a_guide_in_both_languages() {
        for app in ChatApp::ALL {
            let guide = app.guide();
            assert!(!guide.zh.is_empty() && !guide.en.is_empty());
            assert!(!app.processes().is_empty());
        }
    }

    #[test]
    fn utf16_files_are_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.ini");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("D:\\x".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(&file, bytes).unwrap();
        assert_eq!(read_text(&file).as_deref(), Some("D:\\x"));
    }
}
