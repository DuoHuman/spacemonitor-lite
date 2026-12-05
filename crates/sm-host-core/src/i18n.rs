//! Interface language. Only user-facing text is translated: log event names and fields stay
//! English, because `scripts/check-logs.ps1` parses them.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Ru,
}

impl Lang {
    /// Picks the text for this language.
    pub fn t<'a>(self, en: &'a str, ru: &'a str) -> &'a str {
        match self {
            Lang::En => en,
            Lang::Ru => ru,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ru => "ru",
        }
    }

    pub fn from_code(s: &str) -> Option<Lang> {
        match s.to_ascii_lowercase().as_str() {
            "en" => Some(Lang::En),
            "ru" => Some(Lang::Ru),
            _ => None,
        }
    }

    /// Default from the OS locale (`LANG`/`LC_ALL`, or the Windows user locale).
    pub fn system() -> Lang {
        for var in ["LC_ALL", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if v.to_ascii_lowercase().starts_with("ru") {
                    return Lang::Ru;
                }
            }
        }
        if sys_locale_is_ru() {
            Lang::Ru
        } else {
            Lang::En
        }
    }

    /// `1 day`, `2 days` / `1 день`, `2 дня`, `5 дней`.
    pub fn days(self, n: u64) -> String {
        match self {
            Lang::En => format!("{n} {}", if n == 1 { "day" } else { "days" }),
            Lang::Ru => format!("{n} {}", ru_plural(n, "день", "дня", "дней")),
        }
    }

    pub fn items(self, n: u64) -> String {
        match self {
            Lang::En => format!("{n} {}", if n == 1 { "item" } else { "items" }),
            Lang::Ru => format!("{n} {}", ru_plural(n, "элемент", "элемента", "элементов")),
        }
    }

    pub fn files(self, n: u64) -> String {
        match self {
            Lang::En => format!("{n} {}", if n == 1 { "file" } else { "files" }),
            Lang::Ru => format!("{n} {}", ru_plural(n, "файл", "файла", "файлов")),
        }
    }

    /// «2 folders», «3 files», «1 folder and 2 files».
    pub fn folders_files(self, dirs: u64, files: u64) -> String {
        match (dirs, files) {
            (_, 0) => self.folders(dirs),
            (0, _) => self.files(files),
            _ => format!("{} {} {}", self.folders(dirs), if self == Lang::Ru { "и" } else { "and" }, self.files(files)),
        }
    }

    pub fn folders(self, n: u64) -> String {
        match self {
            Lang::En => format!("{n} {}", if n == 1 { "folder" } else { "folders" }),
            Lang::Ru => format!("{n} {}", ru_plural(n, "папка", "папки", "папок")),
        }
    }
}

/// Russian plural form for `n`: 1 день, 2 дня, 5 дней, 11 дней, 21 день, 22 дня.
pub fn ru_plural<'a>(n: u64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let (n10, n100) = (n % 10, n % 100);
    if n10 == 1 && n100 != 11 {
        one
    } else if (2..=4).contains(&n10) && !(12..=14).contains(&n100) {
        few
    } else {
        many
    }
}

#[cfg(windows)]
fn sys_locale_is_ru() -> bool {
    // LANGID of the user default UI language; primary language 0x19 = Russian.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: no arguments, returns a value.
    let id = unsafe { GetUserDefaultUILanguage() };
    id & 0x3FF == 0x19
}

#[cfg(not(windows))]
fn sys_locale_is_ru() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals() {
        let f = |n| Lang::Ru.days(n);
        assert_eq!(f(1), "1 день");
        assert_eq!(f(2), "2 дня");
        assert_eq!(f(5), "5 дней");
        assert_eq!(f(11), "11 дней");
        assert_eq!(f(12), "12 дней");
        assert_eq!(f(21), "21 день");
        assert_eq!(f(22), "22 дня");
        assert_eq!(f(111), "111 дней");
        assert_eq!(Lang::En.days(1), "1 day");
        assert_eq!(Lang::En.days(3), "3 days");
        assert_eq!(Lang::from_code("RU"), Some(Lang::Ru));
    }
}
