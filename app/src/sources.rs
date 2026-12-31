//! Where the entries of a temporary folder come from: the table of common
//! file and folder names that the details list groups them by, and the
//! verdict for each entry.
//!
//! Only rules with `classify = true` (the temporary folders) use it; see
//! "classify" in `docs/rules.md`. diskmate never guesses what an unknown
//! file is for: entries that match no source are grouped by extension and
//! judged only by when they were last changed.

use std::path::Path;
use std::time::{Duration, SystemTime};

use diskmate_rules::{Lang, Verdict};

/// Entries changed this recently may still be in use: "better keep".
pub const RECENT: Duration = Duration::from_secs(24 * 60 * 60);

/// How a source's entries are recognised, by their name.
enum Name {
    /// A wildcard pattern, case-insensitive: `*` any characters, `?` one.
    Glob(&'static str),
    /// A GUID, with or without braces, optionally followed by an
    /// extension: `037106fa-4e50-4887-a7ec-c56d200d5291.tmp`,
    /// `{0F0D2A1C-...}`.
    Guid,
}

/// One known source of temporary files.
pub struct Source {
    pub name: (&'static str, &'static str),
    /// What it is, in one sentence.
    pub explain: (&'static str, &'static str),
    pub verdict: Verdict,
    names: &'static [Name],
}

impl Source {
    pub fn name(&self, lang: Lang) -> &'static str {
        pick(self.name, lang)
    }

    pub fn explain(&self, lang: Lang) -> &'static str {
        pick(self.explain, lang)
    }
}

fn pick(text: (&'static str, &'static str), lang: Lang) -> &'static str {
    match lang {
        Lang::Zh => text.0,
        Lang::En => text.1,
    }
}

/// The table. The first source that matches wins. Only add names whose
/// source is certain; when what the files are for is not certain, use
/// [`Verdict::Depends`].
pub const SOURCES: &[Source] = &[
    Source {
        name: ("Claude Code 会话临时文件", "Claude Code session files"),
        explain: (
            "Claude Code 运行时为会话留下的临时文件，会话结束后就不再需要。",
            "Temporary files Claude Code keeps for its sessions; not needed once a session ends.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob("claude-*")],
    },
    Source {
        name: ("Bun 运行时解压的库", "Libraries unpacked by Bun"),
        explain: (
            "用 Bun 打包的程序（如 Claude Code）启动时解压的库，下次启动会重新解压。",
            "Libraries that programs built with Bun (such as Claude Code) unpack when they start; unpacked again next time.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob(".bun-*")],
    },
    Source {
        name: ("安装程序临时文件（GUID 命名）", "Installer files (GUID names)"),
        explain: (
            "安装程序和更新程序解压用的临时文件，名字是一串随机编号，装完就不再需要。",
            "Files that installers and updaters unpack, named with a random ID; not needed once installed.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Guid],
    },
    Source {
        name: ("浏览器临时文件夹", "Browser temporary folders"),
        explain: (
            "Chrome、Edge 下载和更新时用的临时文件夹，浏览器关掉后就不再需要。",
            "Folders Chrome and Edge use while downloading and updating; not needed once the browser is closed.",
        ),
        verdict: Verdict::Clean,
        names: &[
            Name::Glob("scoped_dir*"),
            Name::Glob("chrome_*"),
            Name::Glob("msedge_*"),
            Name::Glob("edge_BITS_*"),
        ],
    },
    Source {
        name: ("VS Code 临时文件", "VS Code temporary files"),
        explain: (
            "VS Code 和它的扩展运行、更新时留下的临时文件，需要时会重新生成。",
            "Files VS Code and its extensions leave while running and updating; recreated when needed.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob("vscode-*"), Name::Glob("vscode_*")],
    },
    Source {
        name: ("开发工具的构建临时目录", "Build folders of developer tools"),
        explain: (
            "pip、Go 安装或编译时用的临时目录，用完就不再需要。",
            "Folders pip and Go use while installing or building; not needed afterwards.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob("pip-*"), Name::Glob("go-build*")],
    },
    Source {
        name: ("Python 打包程序解压的文件", "Files unpacked by Python apps"),
        explain: (
            "用 PyInstaller 打包的程序启动时解压的文件，下次启动会重新解压。",
            "Files that apps packed with PyInstaller unpack when they start; unpacked again next time.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob("_MEI*")],
    },
    Source {
        name: ("压缩软件临时解压的文件", "Files opened from archives"),
        explain: (
            "在 WinRAR、7-Zip 里直接打开压缩包里的文件时解压出的副本，关掉后就不再需要。",
            "Copies WinRAR and 7-Zip unpack when a file is opened straight from an archive; not needed once closed.",
        ),
        verdict: Verdict::Clean,
        names: &[
            Name::Glob("Rar$*"),
            Name::Glob("7zO*"),
            Name::Glob("7zS*"),
            Name::Glob("7zE*"),
        ],
    },
    Source {
        name: ("Office 复制粘贴临时文件", "Office clipboard files"),
        explain: (
            "Word、Excel 等 Office 程序复制粘贴时留下的临时文件。",
            "Files Word, Excel and other Office apps leave when copying and pasting.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob("msohtmlclip*")],
    },
    Source {
        name: ("NVIDIA 驱动临时文件", "NVIDIA driver files"),
        explain: (
            "NVIDIA 显卡驱动安装和运行时留下的临时文件和缓存，需要时会重新生成。",
            "Files and caches the NVIDIA graphics driver leaves while installing and running; recreated when needed.",
        ),
        verdict: Verdict::Clean,
        names: &[Name::Glob("NVIDIA*")],
    },
    Source {
        name: ("微信、QQ 临时文件", "WeChat and QQ temporary files"),
        explain: (
            "微信、QQ 等腾讯软件收发和打开文件时用的临时文件，可能有还没另存的图片或文件。",
            "Files WeChat, QQ and other Tencent apps use while sending and opening files; may hold pictures or files not saved elsewhere.",
        ),
        verdict: Verdict::Depends,
        names: &[
            Name::Glob("WeChat*"),
            Name::Glob("Weixin*"),
            Name::Glob("xwechat*"),
            Name::Glob("WXWork*"),
            Name::Glob("Tencent*"),
            Name::Glob("QQ*"),
        ],
    },
];

/// The group an entry of a temporary folder falls into.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Bucket {
    /// A known source, by index into [`SOURCES`].
    Known(usize),
    /// Not known: a folder.
    Folder,
    /// Not known: a file with this extension (lower case, without the dot).
    Ext(String),
    /// Not known: a file without an extension.
    NoExt,
}

impl Bucket {
    /// The group an entry belongs to, from its name and whether it is a
    /// folder.
    pub fn of(path: &Path, dir: bool) -> Bucket {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if let Some(i) = SOURCES
            .iter()
            .position(|s| s.names.iter().any(|n| n.matches(&name)))
        {
            return Bucket::Known(i);
        }
        if dir {
            return Bucket::Folder;
        }
        match path.extension().map(|e| e.to_string_lossy().to_lowercase()) {
            Some(ext)
                if !ext.is_empty()
                    && ext.len() <= 8
                    && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
            {
                Bucket::Ext(ext)
            }
            _ => Bucket::NoExt,
        }
    }

    pub fn source(&self) -> Option<&'static Source> {
        match self {
            Bucket::Known(i) => SOURCES.get(*i),
            _ => None,
        }
    }

    pub fn name(&self, lang: Lang) -> String {
        match (self, lang) {
            (Bucket::Known(_), _) => self
                .source()
                .map(|s| s.name(lang))
                .unwrap_or_default()
                .into(),
            (Bucket::Folder, Lang::Zh) => "其他文件夹".into(),
            (Bucket::Folder, Lang::En) => "Other folders".into(),
            (Bucket::Ext(ext), Lang::Zh) => format!("其他 .{ext} 文件"),
            (Bucket::Ext(ext), Lang::En) => format!("Other .{ext} files"),
            (Bucket::NoExt, Lang::Zh) => "其他没有扩展名的文件".into(),
            (Bucket::NoExt, Lang::En) => "Other files without an extension".into(),
        }
    }

    /// What it is. diskmate does not guess what unknown entries are for.
    pub fn explain(&self, lang: Lang) -> &'static str {
        match self.source() {
            Some(source) => source.explain(lang),
            None => pick(
                (
                    "来源不明，只按改动时间判断：24 小时内改过的建议保留，更早的可以清。",
                    "Source unknown, judged by age only: changed in the last 24 hours, better keep; older, safe to clean.",
                ),
                lang,
            ),
        }
    }

    /// The verdict for the group as a whole, before the age of single
    /// entries is looked at: the source's, or `fallback` (the rule's) for
    /// entries that match no source.
    pub fn verdict(&self, fallback: Verdict) -> Verdict {
        self.source().map_or(fallback, |s| s.verdict)
    }
}

/// Whether an entry changed within [`RECENT`] of `now`. An entry whose
/// time is unknown or in the future counts as recent: when in doubt, keep.
pub fn is_recent(modified: Option<SystemTime>, now: SystemTime) -> bool {
    match modified {
        Some(modified) => now
            .duration_since(modified)
            .map_or(true, |age| age < RECENT),
        None => true,
    }
}

/// The verdict for one entry: "better keep" when it changed recently,
/// otherwise its group's.
pub fn verdict(
    bucket: &Bucket,
    fallback: Verdict,
    modified: Option<SystemTime>,
    now: SystemTime,
) -> Verdict {
    if is_recent(modified, now) {
        Verdict::Keep
    } else {
        bucket.verdict(fallback)
    }
}

impl Name {
    fn matches(&self, name: &str) -> bool {
        match self {
            Name::Glob(pattern) => glob(pattern.as_bytes(), name.as_bytes()),
            Name::Guid => is_guid_name(name),
        }
    }
}

/// Case-insensitive wildcard match of a whole name (ASCII case folding).
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    // Where to resume after the last `*`: pattern position after it, and
    // the name position it currently stands for.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p + 1, n));
                p += 1;
            }
            Some(&c) if c == b'?' || c.eq_ignore_ascii_case(&name[n]) => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((after, from)) => {
                    p = after;
                    n = from + 1;
                    star = Some((after, from + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// `8-4-4-4-12` hex digits, optionally in braces, optionally followed by an
/// extension.
fn is_guid_name(name: &str) -> bool {
    let (rest, braced) = match name.strip_prefix('{') {
        Some(rest) => (rest, true),
        None => (name, false),
    };
    let bytes = rest.as_bytes();
    if bytes.len() < 36 {
        return false;
    }
    let shape_ok = bytes[..36].iter().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => *b == b'-',
        _ => b.is_ascii_hexdigit(),
    });
    if !shape_ok {
        return false;
    }
    let tail = &rest[36..];
    let tail = if braced {
        match tail.strip_prefix('}') {
            Some(t) => t,
            None => return false,
        }
    } else {
        tail
    };
    tail.is_empty() || tail.starts_with('.')
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn bucket(name: &str) -> Bucket {
        Bucket::of(
            &PathBuf::from(r"C:\Users\me\AppData\Local\Temp").join(name),
            false,
        )
    }

    fn source_name(name: &str) -> String {
        bucket(name).name(Lang::En)
    }

    #[test]
    fn known_names_are_grouped_by_source() {
        assert_eq!(
            source_name("claude-session-monitor-AzCvcX"),
            "Claude Code session files"
        );
        assert_eq!(
            source_name(".bun-1440683196-ec0fa178f1aa34c.dll"),
            "Libraries unpacked by Bun"
        );
        assert_eq!(
            source_name("037106fa-4e50-4887-a7ec-c56d200d5291.tmp"),
            "Installer files (GUID names)"
        );
        assert_eq!(
            source_name("{0F0D2A1C-4B5E-4F6A-8B7C-9D0E1F2A3B4C}"),
            "Installer files (GUID names)"
        );
        assert_eq!(
            source_name("scoped_dir12345_678"),
            "Browser temporary folders"
        );
        assert_eq!(source_name("_MEI123456"), "Files unpacked by Python apps");
        assert_eq!(
            source_name("Rar$EXa1234.5678"),
            "Files opened from archives"
        );
        // Case does not matter.
        assert_eq!(source_name("CLAUDE-X"), "Claude Code session files");
        assert_eq!(source_name("wechat_tmp"), "WeChat and QQ temporary files");
        assert_eq!(
            bucket("WeChat_tmp").verdict(Verdict::Clean),
            Verdict::Depends
        );
    }

    #[test]
    fn unknown_names_are_grouped_by_extension() {
        assert_eq!(bucket("hhdl"), Bucket::NoExt);
        assert_eq!(bucket("setup.LOG"), Bucket::Ext("log".into()));
        assert_eq!(bucket("a.b.tmp"), Bucket::Ext("tmp".into()));
        assert_eq!(bucket("weird.ext with space"), Bucket::NoExt);
        assert_eq!(
            Bucket::of(Path::new(r"C:\Temp\cdl"), true),
            Bucket::Folder,
            "folders that match no source"
        );
        // A known source wins over the extension and over being a folder.
        assert_eq!(
            Bucket::of(Path::new(r"C:\Temp\claude-1"), true),
            Bucket::Known(0)
        );
        assert_eq!(Bucket::Ext("tmp".into()).name(Lang::Zh), "其他 .tmp 文件");
        assert_eq!(Bucket::Folder.name(Lang::En), "Other folders");
        // Unknown entries take the rule's verdict.
        assert_eq!(Bucket::NoExt.verdict(Verdict::Clean), Verdict::Clean);
        assert_eq!(Bucket::NoExt.verdict(Verdict::Depends), Verdict::Depends);
    }

    #[test]
    fn guid_names_must_have_the_exact_shape() {
        assert!(is_guid_name("cdcb7d1b-88d4-4473-8b14-3befed854ccb.tmp"));
        assert!(is_guid_name("CDCB7D1B-88D4-4473-8B14-3BEFED854CCB"));
        assert!(is_guid_name("{cdcb7d1b-88d4-4473-8b14-3befed854ccb}"));
        assert!(!is_guid_name("{cdcb7d1b-88d4-4473-8b14-3befed854ccb"));
        assert!(!is_guid_name("cdcb7d1b-88d4-4473-8b14-3befed854cc"));
        assert!(!is_guid_name("cdcb7d1b_88d4_4473_8b14_3befed854ccb"));
        assert!(!is_guid_name("zdcb7d1b-88d4-4473-8b14-3befed854ccb"));
        assert!(!is_guid_name("cdcb7d1b-88d4-4473-8b14-3befed854ccbX"));
    }

    #[test]
    fn globs_match_whole_names() {
        assert!(glob(b"claude-*", b"claude-"));
        assert!(glob(b"*", b""));
        assert!(glob(b"a*b*c", b"aXXbYYc"));
        assert!(glob(b"a*c", b"abcbc"));
        assert!(!glob(b"a*c", b"abcb"));
        assert!(glob(b"7z?", b"7zO"));
        assert!(!glob(b"QQ*", b"xQQ"));
    }

    #[test]
    fn recent_entries_are_kept_whatever_their_source() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100 * 24 * 3600);
        let ago = |hours: u64| Some(now - Duration::from_secs(hours * 3600));
        let unknown = Bucket::Ext("tmp".into());
        let installer = bucket("037106fa-4e50-4887-a7ec-c56d200d5291.tmp");

        // Two minutes, 23 hours: better keep, known or not.
        let two_minutes = Some(now - Duration::from_secs(120));
        assert_eq!(
            verdict(&unknown, Verdict::Clean, two_minutes, now),
            Verdict::Keep
        );
        assert_eq!(
            verdict(&installer, Verdict::Clean, two_minutes, now),
            Verdict::Keep
        );
        assert_eq!(
            verdict(&unknown, Verdict::Clean, ago(23), now),
            Verdict::Keep
        );
        // From 24 hours on: the group's verdict.
        assert_eq!(
            verdict(&unknown, Verdict::Clean, ago(24), now),
            Verdict::Clean
        );
        assert_eq!(
            verdict(&installer, Verdict::Clean, ago(48), now),
            Verdict::Clean
        );
        let chat = bucket("WeChat_1");
        assert_eq!(
            verdict(&chat, Verdict::Clean, ago(48), now),
            Verdict::Depends
        );
        // Unknown or future times: keep.
        assert_eq!(verdict(&unknown, Verdict::Clean, None, now), Verdict::Keep);
        let future = Some(now + Duration::from_secs(3600));
        assert_eq!(
            verdict(&unknown, Verdict::Clean, future, now),
            Verdict::Keep
        );
    }

    #[test]
    fn every_source_is_described_in_both_languages() {
        for source in SOURCES {
            for lang in [Lang::Zh, Lang::En] {
                assert!(!source.name(lang).trim().is_empty());
                assert!(!source.explain(lang).trim().is_empty());
            }
            assert!(!source.names.is_empty());
        }
    }
}
