//! Offline UI localization for EbbTop.
//!
//! Three locales live in this file: English (the default and the per-string
//! fallback), Mainland Simplified Chinese (`zh-Hans-CN`) and Taiwan
//! Traditional Chinese (`zh-Hant-TW`). There are no locale files, no network
//! and no translation service: the strings are compiled in, and one macro
//! invocation below is the single source of truth for the key set, so a key
//! that is missing a locale is a compile error rather than a silent English
//! fallback.
//!
//! Two bundled Noto Sans CJK regional faces (SIL OFL 1.1, pinned and
//! hash-recorded in `assets/fonts/PROVENANCE.md`) are compiled in with
//! `include_bytes!` and appended *behind* the existing Latin faces, so English
//! metrics are unchanged and any CJK text — UI strings or raw host/process
//! data — has real glyphs offline.
//!
//! What is *not* here: canonical text from `ebbtop-core` (error tags, log
//! lines, the support summary), config keys/values, and raw host data. Those
//! stay English/verbatim by design (see `docs/l10n-scope.md`).

use egui::text::{FontData, FontFamily};
use std::sync::Arc;

/// Bundled Simplified Chinese face (`Noto Sans SC` Regular 2.004).
pub const FONT_ZH_HANS: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Regular.otf");
/// Bundled Taiwan Traditional Chinese face (`Noto Sans TC` Regular 2.004).
pub const FONT_ZH_HANT: &[u8] = include_bytes!("../assets/fonts/NotoSansTC-Regular.otf");

const FONT_ZH_HANS_NAME: &str = "noto-sans-sc";
const FONT_ZH_HANT_NAME: &str = "noto-sans-tc";

/// The exact checked-in OFL text for the bundled faces, compiled into the
/// executable with `include_str!` so the license and copyright are readable
/// offline from the shipped binary (Settings > Display). The file is the
/// upstream license for the pinned font commit (see `assets/fonts/PROVENANCE.md`);
/// `l10n`'s notice test compares this constant to the file on disk, so the
/// displayed text cannot drift from the checked-in bytes.
pub const FONT_LICENSE_TEXT: &str = include_str!("../assets/fonts/LICENSE-OFL.txt");

thread_local! {
    static ACTIVE: std::cell::Cell<Locale> = const { std::cell::Cell::new(Locale::English) };
}

// ---------------------------------------------------------------- locales ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Locale {
    /// The default, and the fallback for any value this build does not know.
    #[default]
    English,
    /// Mainland Simplified Chinese.
    ZhHansCn,
    /// Taiwan Traditional Chinese.
    ZhHantTw,
}

impl Locale {
    pub const ALL: [Locale; 3] = [Locale::English, Locale::ZhHansCn, Locale::ZhHantTw];

    /// Canonical value stored in `config.json`'s `language` field.
    pub fn id(self) -> &'static str {
        match self {
            Locale::English => "en",
            Locale::ZhHansCn => "zh-Hans-CN",
            Locale::ZhHantTw => "zh-Hant-TW",
        }
    }

    /// The active locale for this thread, set at the top of `App::draw`.
    /// Widgets that paint without a `loc` in hand (the painted meters)
    /// read it to tag their AccessKit nodes with the UI language (A-11).
    pub fn active() -> Locale {
        ACTIVE.with(|a| a.get())
    }

    /// Record the locale `App::draw` resolved for this frame.
    pub fn set_active(loc: Locale) {
        ACTIVE.with(|a| a.set(loc));
    }

    /// The name shown in the Settings language picker, in its own language.
    /// Never translated: a user looking for their own language must be able to
    /// read the option in that language.
    pub fn native_name(self) -> &'static str {
        match self {
            Locale::English => "English",
            Locale::ZhHansCn => "简体中文",
            Locale::ZhHantTw => "繁體中文（台灣）",
        }
    }

    /// Resolve a stored config value. Exact canonical ids only: a hand-edited
    /// value, a future locale, a wrong case or a blank string resolves to
    /// English instead of panicking or guessing. Hong Kong (`zh-Hant-HK`) is
    /// deliberately not a locale of this build.
    pub fn from_config(raw: &str) -> Self {
        match raw.trim() {
            "zh-Hans-CN" => Locale::ZhHansCn,
            "zh-Hant-TW" => Locale::ZhHantTw,
            _ => Locale::English,
        }
    }
}

/// Post-pass that puts the active BCP-47 tag on the whole AccessKit tree
/// (A-11, issue #91). egui 0.37's adapter never calls `set_language`, so
/// its built-in widgets (buttons, fields, menus) reached the platform
/// untagged; nodes this app creates itself already set the tag explicitly
/// and keep doing so. egui produces a complete tree every frame and calls
/// `output_hook` after building it, so tagging every node here covers the
/// root and the built-ins too. The locale is `Locale::active`, set at the
/// top of `App::draw` on the same thread this hook runs on.
pub struct AccessKitLanguagePlugin;

impl egui::plugin::Plugin for AccessKitLanguagePlugin {
    fn debug_name(&self) -> &'static str {
        "ebbtop-ui-language"
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        let Some(update) = output.platform_output.accesskit_update.as_mut() else {
            return;
        };
        let language = Locale::active().id();
        for (_, node) in &mut update.nodes {
            node.set_language(language);
        }
    }
}

impl std::fmt::Display for Locale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

// ------------------------------------------------------------------- keys ---

/// One localized string: the English source and its two translations. Every
/// key carries all three strings, so "untranslated" is never implicit.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    pub en: &'static str,
    pub sc: &'static str,
    pub tc: &'static str,
}

/// The key set and the three string tables, defined in one place: the enum,
/// `Key::ALL` and `entry()` are generated together, so a key cannot exist
/// without its strings and a missing locale is a compile error.
macro_rules! strings {
    ($( $variant:ident => ($en:expr, $sc:expr, $tc:expr) ),* $(,)?) => {
        /// Every user-facing string of the localized slice.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Key {
            $( $variant ),*
        }

        impl Key {
            /// Every key, for parity, coverage and placeholder tests.
            #[cfg_attr(not(test), allow(dead_code))]
            pub const ALL: &'static [Key] = &[ $( Key::$variant ),* ];
        }

        fn entry(key: Key) -> Entry {
            match key {
                $( Key::$variant => Entry { en: $en, sc: $sc, tc: $tc } ),*
            }
        }
    };
}

strings! {
    // ---- Onboarding wizard ------------------------------------------------
    OnbTitle => ("Welcome to EbbTop", "欢迎使用 EbbTop", "歡迎使用 EbbTop"),
    OnbIntro => (
        "Add your first host. The token is stored in the OS credential store.",
        "添加你的第一台主机。令牌保存在操作系统的凭据存储中。",
        "新增你的第一台主機。權杖儲存在作業系統的認證存放區中。"
    ),
    OnbManualHeader => ("Or enter the address yourself", "或者自己输入地址", "或者自行輸入位址"),
    OnbPortHint => (
        "Agent port 45976; token file ~/services/ebbtop-agent/ebbtop.token on the agent host.",
        "代理端口 45976；令牌文件位于代理主机上的 ~/services/ebbtop-agent/ebbtop.token。",
        "代理程式連接埠 45976；權杖檔案位於代理主機上的 ~/services/ebbtop-agent/ebbtop.token。"
    ),
    OnbFetchHint => (
        "Fetch it with: ssh user@host cat ~/services/ebbtop-agent/ebbtop.token (| pbcopy / | Set-Clipboard)",
        "获取方式：ssh user@host cat ~/services/ebbtop-agent/ebbtop.token（| pbcopy / | Set-Clipboard）",
        "取得方式：ssh user@host cat ~/services/ebbtop-agent/ebbtop.token（| pbcopy / | Set-Clipboard）"
    ),
    OnbBareHostTip => (
        "Tip: a bare hostname works — ws://, :45976 and /ws are added.",
        "提示：直接输入主机名即可 — 会自动补上 ws://、:45976 和 /ws。",
        "提示：直接輸入主機名稱即可 — 會自動補上 ws://、:45976 和 /ws。"
    ),
    LabelName => ("Name", "名称", "名稱"),
    LabelUrl => ("URL", "URL", "URL"),
    LabelToken => ("Token", "令牌", "權杖"),
    HintServerName => ("myserver", "myserver", "myserver"),
    HintUrlLong => (
        "myserver or ws://host:45976/ws",
        "myserver 或 ws://host:45976/ws",
        "myserver 或 ws://host:45976/ws"
    ),
    HintPasteToken => ("paste the agent token", "粘贴代理令牌", "貼上代理程式權杖"),
    AccessAgentToken => ("Agent token", "代理令牌", "代理程式權杖"),
    BtnTest => ("Test", "测试", "測試"),
    TestPassed => ("tested", "已测试", "已測試"),
    BtnSaveConnect => ("Save and connect", "保存并连接", "儲存並連線"),
    BtnUsePairingCode => ("Use a pairing code", "使用配对码", "使用配對碼"),
    HoverUsePairingCode => (
        "probe the address above and exchange a 6-digit code for a token",
        "探测上面的地址，用 6 位配对码换取令牌",
        "探測上方的位址，用 6 位數配對碼換取權杖"
    ),
    BtnSkip => ("Skip", "跳过", "略過"),
    NoteSaveUnlock => (
        "Save unlocks after a green Test for these exact values.",
        "对当前值测试通过后，保存才会解锁。",
        "對目前的值測試通過後，儲存才會解鎖。"
    ),
    NoteFieldsChanged => (
        "fields changed since the last green Test — Test again to unlock Save",
        "字段在上次测试通过后已更改 — 请重新测试以解锁保存",
        "欄位在上次測試通過後已變更 — 請重新測試以解鎖儲存"
    ),
    Testing => ("testing…", "正在测试…", "正在測試…"),
    NoteTypedTokenOverride => (
        "using the token you typed instead of the paired credential",
        "使用你输入的令牌，而不是配对得到的凭据",
        "使用你輸入的權杖，而不是配對取得的認證"
    ),
    NotePairedCredential => (
        "credential: issued by pairing and stored in the OS credential store (not shown)",
        "凭据：由配对签发并保存在操作系统的凭据存储中（不显示）",
        "認證：由配對簽發並儲存在作業系統的認證存放區中（不顯示）"
    ),
    WillConnectTo => ("will connect to {}", "将连接到 {}", "將連線到 {}"),
    ConnectedTo => ("connected: {}", "已连接：{}", "已連線：{}"),
    LogLine => ("log: {}", "日志：{}", "記錄檔：{}"),
    BtnOpenLogs => ("Open logs", "打开日志", "開啟記錄檔"),
    BtnCopySupportSummary => ("Copy support summary", "复制支持摘要", "複製支援摘要"),
    NoteNoCredential => (
        "no credential yet: pair with a 6-digit code from `ebbtop-agent --pair` on the host, or paste the agent token (`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`)",
        "还没有凭据：用主机上 `ebbtop-agent --pair` 生成的 6 位配对码配对，或粘贴代理令牌（`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`）",
        "還沒有認證：用主機上 `ebbtop-agent --pair` 產生的 6 位數配對碼配對，或貼上代理程式權杖（`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`）"
    ),
    NoteTestFirst => (
        "Test the connection first — Save unlocks after a green Test for these exact values",
        "请先测试连接 — 对当前值测试通过后保存才会解锁",
        "請先測試連線 — 對目前的值測試通過後儲存才會解鎖"
    ),
    TestUnavailable => (
        "test unavailable (no runtime)",
        "无法测试（没有运行时）",
        "無法測試（沒有執行階段）"
    ),
    PairedSavedOnboarding => (
        "paired with {}: token saved in the OS credential store. Test to unlock Save.",
        "已与 {} 配对：令牌已保存在操作系统的凭据存储中。测试后即可保存。",
        "已與 {} 配對：權杖已儲存在作業系統的認證存放區中。測試後即可儲存。"
    ),
    PairedSessionOnlyOnboarding => (
        "paired with {}: the OS credential store is unavailable, so the token is kept for this session only. Test to unlock Save.",
        "已与 {} 配对：操作系统的凭据存储不可用，令牌仅在本次会话中保留。测试后即可保存。",
        "已與 {} 配對：作業系統的認證存放區無法使用，權杖僅在本次工作階段中保留。測試後即可儲存。"
    ),
    PairedSavedSettings => (
        "paired {}: token saved in the OS credential store — Test it in the list above, then set it active.",
        "已与 {} 配对：令牌已保存在操作系统的凭据存储中 — 请在上面的列表中测试，然后设为当前来源。",
        "已與 {} 配對：權杖已儲存在作業系統的認證存放區中 — 請在上方的清單中測試，然後設為目前來源。"
    ),
    PairedSessionOnlySettings => (
        "paired {}: the OS credential store is unavailable, so the token is kept for this session only.",
        "已与 {} 配对：操作系统的凭据存储不可用，令牌仅在本次会话中保留。",
        "已與 {} 配對：作業系統的認證存放區無法使用，權杖僅在本次工作階段中保留。"
    ),
    PairedNotAdded => (
        "paired, but the source was not added: {}",
        "配对成功，但未能添加来源：{}",
        "配對成功，但未能新增來源：{}"
    ),

    // ---- Settings window --------------------------------------------------
    SettingsTitle => ("Settings", "设置", "設定"),
    TabSources => ("Sources", "来源", "來源"),
    TabDisplay => ("Display", "显示", "顯示"),
    TabConnection => ("Connection", "连接", "連線"),
    TabUpdates => ("Updates", "更新", "更新"),
    TabTheme => ("Theme", "主题", "主題"),
    ThemeIntro => (
        "Colours for every panel, graph and badge. A pick applies immediately and is saved to config.json.",
        "所有面板、图表和标记的颜色。选择后立即生效，并保存到 config.json。",
        "所有面板、圖表與標記的顏色。選擇後立即生效，並儲存到 config.json。"
    ),
    ThemeDark => ("Dark", "深色", "深色"),
    ThemeLight => ("Light", "浅色", "淺色"),
    ThemeContrast => ("High contrast", "高对比度", "高對比度"),
    ThemeUserNote => (
        "User theme files are not contrast-checked: an edit can reduce readability.",
        "用户主题文件不进行对比度检查：修改可能降低可读性。",
        "使用者主題檔案不進行對比度檢查：修改可能降低可讀性。"
    ),
    ThemeShadowRule => (
        "A file named like a built-in theme (dark, light, contrast) replaces it.",
        "与内置主题同名的文件（dark、light、contrast）会替换该主题。",
        "與內建主題同名的檔案（dark、light、contrast）會取代該主題。"
    ),
    ThemeFolderHint => ("One JSON file per theme in {}", "每个主题一个 JSON 文件：{}", "每個主題一個 JSON 檔案：{}"),
    BtnOpenThemeFolder => ("Open theme folder", "打开主题文件夹", "開啟主題資料夾"),
    BtnReloadThemes => ("Reload", "重新加载", "重新載入"),
    BtnSaveThemeFile => ("Save as file", "保存为文件", "儲存為檔案"),
    ThemeSaved => ("wrote {}", "已写入 {}", "已寫入 {}"),
    ThemeReloaded => ("reloaded {} theme file(s)", "已重新加载 {} 个主题文件", "已重新載入 {} 個主題檔案"),
    ThemeFileError => ("{}: {}", "{}：{}", "{}：{}"),
    ThemeFolderFailed => (
        "cannot open the theme folder: {}",
        "无法打开主题文件夹：{}",
        "無法開啟主題資料夾：{}"
    ),
    NoSourcesAddBelow => (
        "no sources yet; add one below",
        "还没有来源；请在下面添加",
        "還沒有來源；請在下方新增"
    ),
    HoverSetActiveSource => ("set active source", "设为当前来源", "設為目前來源"),
    BtnRemove => ("Remove", "移除", "移除"),
    HoverConnectOnce => ("connect once to {}", "连接一次 {}", "連線一次 {}"),
    AccessNewSourceName => ("New source name", "新来源名称", "新來源名稱"),
    AccessNewSourceUrl => ("New source URL", "新来源 URL", "新來源 URL"),
    AccessNewSourceToken => ("New source token", "新来源令牌", "新來源權杖"),
    HintAddToken => (
        "paste the agent token now, or add and paste it later",
        "可在此粘贴代理令牌，也可先添加之后再粘贴",
        "可在此貼上代理程式權杖，也可先新增之後再貼上"
    ),
    HintUrlShort => ("ws://host:port/ws", "ws://host:port/ws", "ws://host:port/ws"),
    BtnAdd => ("Add", "添加", "新增"),
    AddedSource => ("added {}", "已添加 {}", "已新增 {}"),
    PairNewHost => ("Pair a new host", "配对新主机", "配對新主機"),
    PairRunHint => (
        "Run `ebbtop-agent --pair` on the host for a 6-digit code (about 5 minutes, one use), then pick it below or type its address. No token copying needed.",
        "在主机上运行 `ebbtop-agent --pair` 获取 6 位配对码（约 5 分钟有效，仅可使用一次），然后在下面选择它或输入地址。无需复制令牌。",
        "在主機上執行 `ebbtop-agent --pair` 取得 6 位數配對碼（約 5 分鐘有效，僅可使用一次），然後在下方選擇它或輸入位址。無需複製權杖。"
    ),
    LabelAddress => ("Address", "地址", "位址"),
    HintHostOrWs => ("host or ws://host:45976/ws", "主机或 ws://host:45976/ws", "主機或 ws://host:45976/ws"),
    AccessAddressToPair => ("Address to pair with", "用于配对的地址", "用於配對的位址"),
    BtnPairWithCode => ("Pair with code", "用配对码配对", "用配對碼配對"),
    HoverPairWithCode => (
        "pair with the address you typed, using a 6-digit code",
        "用你输入的地址和 6 位配对码进行配对",
        "用你輸入的位址和 6 位數配對碼進行配對"
    ),
    BadUrl => ("bad URL: {}", "地址无效：{}", "位址無效：{}"),
    NameEmpty => ("name is empty", "名称为空", "名稱為空"),
    SourceExists => (
        "source \"{}\" already exists",
        "来源“{}”已存在",
        "來源「{}」已存在"
    ),
    PanelsHeader => ("Panels", "面板", "面板"),
    PanelCpu => ("CPU", "CPU", "CPU"),
    PanelGpu => ("GPU", "GPU", "GPU"),
    PanelMem => ("Mem", "内存", "記憶體"),
    PanelNet => ("Net", "网络", "網路"),
    PanelDisk => ("Disk", "磁盘", "磁碟"),
    // ---- Dashboard modules (resource zone) ---------------------------------
    TabModules => ("Modules", "模块", "模組"),
    ModuleAdd => ("Add module", "添加模块", "新增模組"),
    ModuleActions => ("Actions", "模块操作", "模組操作"),
    ModuleMoveUp => ("Move up", "上移", "上移"),
    ModuleMoveDown => ("Move down", "下移", "下移"),
    ModuleReset => ("Reset to defaults", "恢复默认", "還原預設值"),
    ModuleResetNote => (
        "Puts back the eight dashboard modules a new install shows: five resource modules and three process modules, expanded, in their usual columns, with no pinned targets or presets.",
        "恢复新安装时的八个仪表板模块：五个资源模块和三个进程模块，全部展开、位于原来的栏位、不固定目标或预设。",
        "還原為新安裝時的八個儀表板模組：五個資源模組與三個處理程序模組，全部展開、位於原本的欄位、不固定目標或預設。"
    ),
    ModuleGroupResource => ("Resource modules", "资源模块", "資源模組"),
    ModuleGroupProcess => ("Process modules", "进程模块", "處理程序模組"),
    ModuleZoneNote => (
        "A module's zone is fixed by its kind, so Move up and Move down reorder within a group only.",
        "模块所属区域由类型固定，上移和下移只会在组内调整顺序。",
        "模組所屬區域由類型固定，上移與下移只會在群組內調整順序。"
    ),
    ModuleDetailShared => (
        "All process-detail modules show the same selected process.",
        "所有进程详情模块都显示同一个选中的进程。",
        "所有處理程序詳細資料模組都顯示同一個選取的處理程序。"
    ),
    ModuleLayout => ("Layout", "布局", "版面配置"),
    ModuleLayoutPaired => ("Two columns", "双栏", "雙欄"),
    ModuleLayoutStacked => ("One column", "单栏", "單欄"),
    ModuleColumnLeft => ("left column", "左栏", "左欄"),
    ModuleColumnRight => ("right column", "右栏", "右欄"),
    ModuleOtherColumn => ("Move to the other column", "移到另一栏", "移到另一欄"),
    ModuleTarget => ("Target", "目标", "目標"),
    ModuleNoTarget => (
        "CPU and memory describe the whole host, so every instance of them draws the same data.",
        "CPU 和内存描述整台主机，因此同类实例显示的数据相同。",
        "CPU 與記憶體描述整台主機，因此同類執行個體顯示的資料相同。"
    ),
    ModuleMissingTarget => (
        "{} is not reported by this host",
        "本主机未报告 {}",
        "本主機未回報 {}"
    ),
    TopHeight => ("Top height", "顶部高度", "頂部高度"),
    Dense => ("Dense", "紧凑", "精簡"),
    HoverDense => ("tighter spacing", "更紧凑的间距", "更精簡的間距"),
    LogScale => ("log scale", "对数刻度", "對數刻度"),
    LanguageLabel => ("Language", "语言", "語言"),
    LanguageHover => (
        "app language; applies immediately and is saved for the next start",
        "应用语言；立即生效，并在下次启动时沿用",
        "應用程式語言；立即生效，並在下次啟動時沿用"
    ),
    SourceLine => ("source: {}", "来源：{}", "來源：{}"),
    NoSourcesAddUnder => (
        "no sources yet; add one under Sources",
        "还没有来源；请在“来源”中添加",
        "還沒有來源；請在「來源」中新增"
    ),
    TokenGateNoCredential => (
        "the token field unlocks once there is a source: add the first host under Sources, then paste its token here",
        "有来源后才能填写令牌：请先在“来源”中添加第一台主机，再回到此处粘贴其令牌",
        "有來源後才能填寫權杖：請先在「來源」中新增第一台主機，再回到此處貼上其權杖"
    ),
    LabelAgentUrl => ("Agent URL", "代理 URL", "代理程式 URL"),
    LabelAgentVersion => ("Agent version", "代理版本", "代理程式版本"),
    AgentVersionUnknown => ("unknown", "未知", "未知"),
    AgentOutdated => (
        "agent {} is behind EbbTop {}; upgrade with {}, then read {} if it stays behind",
        "代理 {} 落后于 EbbTop {}；升级命令：{}；若仍落后，请查看 {}",
        "代理程式 {} 落後於 EbbTop {}；升級指令：{}；若仍落後，請查看 {}"
    ),
    LegacyCarrierNote => (
        "This agent predates the header token carrier (older than 0.5.3) and accepted the token through the legacy ?token= fallback — your token is not wrong. Upgrade the agent to 0.5.3 or newer with the pinned upgrade command in the outdated-agent notice above in Settings > Connection; the legacy fallback will be removed once the upgrade sequence is complete.",
        "此代理早于头部令牌载体（版本低于 0.5.3），它通过旧版 ?token= 回退方式接受了令牌——您的令牌没有错。请用“设置 > 连接”中上方过期代理通知里的固定升级命令，将代理升级到 0.5.3 或更高版本；旧版回退将在升级顺序完成后移除。",
        "此代理程式早於標頭權杖載體（版本低於 0.5.3），它透過舊版 ?token= 回退方式接受了權杖——您的權杖沒有錯。請用「設定 > 連線」中上方過期代理程式通知裡的固定升級指令，將代理程式升級到 0.5.3 或更高版本；舊版回退將在升級順序完成後移除。"
    ),
    BtnDismiss => ("Dismiss", "忽略", "忽略"),
    // ---- Pushed agent upgrade (0.5.1) ------------------------------------
    BtnSendPackage => ("Send package to host", "发送安装包到主机", "傳送安裝包到主機"),
    UpgradeNotPossible => (
        "pushed upgrade unavailable for this host: {}",
        "此主机不支持推送升级：{}",
        "此主機不支援推送升級：{}"
    ),
    UpgradeInFlight => (
        "sending the verified package…",
        "正在发送已验证的安装包…",
        "正在傳送已驗證的安裝包…"
    ),
    UpgradeRunning => (
        "upgrading; watching the host for 180 s",
        "正在升级；将在 180 秒内观察主机",
        "正在升級；將在 180 秒內觀察主機"
    ),
    UpgradeConfirmed => ("agent {} -> {} confirmed", "代理 {} -> {} 已确认", "代理程式 {} -> {} 已確認"),
    UpgradeRestartedOnPrevious => (
        "the host restarted on the previous version; the installer's account is in {}",
        "主机已重启并仍运行先前版本；安装器记录请查看 {}",
        "主機已重新啟動並仍執行先前的版本；安裝器記錄請查看 {}"
    ),
    UpgradeUnsupported => (
        "the host refused a pushed upgrade: {}",
        "主机拒绝了推送升级：{}",
        "主機拒絕了推送升級：{}"
    ),
    UpgradeFailed => ("pushed upgrade failed: {}", "推送升级失败：{}", "推送升級失敗：{}"),
    HintKeepSavedToken => (
        "leave empty to keep the saved token",
        "留空以保留已保存的令牌",
        "留空以保留已儲存的權杖"
    ),
    LabelStored => ("Stored", "存储位置", "儲存位置"),
    StoredEnv => ("from environment variable", "来自环境变量", "來自環境變數"),
    StoredKeyring => ("in OS credential store", "在操作系统的凭据存储中", "在作業系統的認證存放區中"),
    StoredMissing => ("no token saved", "未保存令牌", "未儲存權杖"),
    StoredError => ("credential store error: {}", "凭据存储错误：{}", "認證存放區錯誤：{}"),
    ConfigPath => ("config: {}", "配置：{}", "設定：{}"),
    BtnSaveReconnect => ("Save and reconnect", "保存并重新连接", "儲存並重新連線"),
    ConfigNotSaved => ("config not saved: {}", "配置未保存：{}", "設定未儲存：{}"),
    TokenSessionOnly => (
        "token used for this session only, store failed: {}",
        "令牌仅在本次会话中使用，存储失败：{}",
        "權杖僅在本次工作階段中使用，儲存失敗：{}"
    ),
    TokenNotStored => (
        "the credential store refused the token, so it was NOT saved: {} — enter it again in Connection once this source is active",
        "凭据存储拒绝了该令牌，因此未保存：{} — 待此来源设为当前后，请在“连接”中重新输入",
        "認證存放區拒絕了該權杖，因此未儲存：{} — 待此來源設為目前後，請在「連線」中重新輸入"
    ),
    UpdatesNeverChecked => ("never checked", "从未检查", "從未檢查"),
    UpdatesChecking => ("checking…", "正在检查…", "正在檢查…"),
    UpdatesAvailable => ("{} available", "{} 可用", "{} 可用"),
    UpdatesUpToDate => ("up to date ({})", "已是最新（{}）", "已是最新（{}）"),
    UpdatesFailed => ("update failed: {}", "更新失败：{}", "更新失敗：{}"),
    UpdatesApproved => ("{} approved", "{} 已批准", "{} 已核准"),
    UpdatesDownloading => ("downloading {} ({} MB)", "正在下载 {}（{} MB）", "正在下載 {}（{} MB）"),
    UpdatesReadyRestart => ("{} ready to restart", "{} 可以重启安装", "{} 可以重新啟動安裝"),
    BtnCheckUpdates => ("Check for updates", "检查更新", "檢查更新"),
    BtnDownloadUpdate => ("Download update {}", "下载更新 {}", "下載更新 {}"),
    // Opt-in Dev channel (#132), GitHub build only: the Settings > Updates
    // picker. Dev is rolling main, never Beta (Beta stays reserved for a
    // future soaked release candidate); the hover says so plainly.
    UpdateChannelLabel => ("Update channel", "更新频道", "更新頻道"),
    UpdateChannelStable => ("Stable", "稳定版", "穩定版"),
    UpdateChannelDev => ("Dev", "开发版", "開發版"),
    UpdateChannelDevHover => (
        "rolling main builds, may break — no Store equivalent; switch back to Stable any time",
        "滚动的 main 构建，可能不稳定 — 没有商店对应版本；可随时切回稳定版",
        "滾動的 main 建置，可能不穩定 — 沒有商店對應版本；可隨時切回穩定版"
    ),
    // Dev -> stable migration (#132): shown in the update dialog when the
    // stable release for the running Dev build's base is offered instead.
    // Installing it does not switch the channel; that stays the user's
    // Settings choice.
    UpdateStableMigrationNote => (
        "This stable release is the one your Dev build was based on. Updating installs it; whether you stay on the Dev channel is your choice in Settings.",
        "此稳定版是您的开发版构建所基于的版本。更新将安装它；是否继续使用开发频道由您在设置中决定。",
        "此穩定版是您的開發版建置所基於的版本。更新將安裝它；是否繼續使用開發頻道由您在設定中決定。"
    ),
    // Client-updater preflight (#safeguard 3): behind hosts are named with
    // the minimum compatible agent twice (older than {}, upgrade to {}
    // or newer); unknown hosts are a separate line, rendered only when
    // some host has not reported a readable agent version yet.
    UpdateAgentsBehind => (
        "Agents behind: {} run an agent older than {}. This update still works with them through the legacy token carrier, but upgrade those agents to {} or newer.",
        "代理落后：{} 运行的代理版本低于 {}。本次更新仍可通过旧版令牌载体与它们配合使用，但请将这些代理升级到 {} 或更高版本。",
        "代理程式落後：{} 執行的代理程式版本低於 {}。本次更新仍可透過舊版權杖載體與它們配合使用，但請將這些代理程式升級到 {} 或更高版本。"
    ),
    UpdateAgentsUnknown => (
        "Not reported yet: {}. If any of these run EbbTop 0.5.2 or older, upgrade its agent before or soon after this update.",
        "尚未报告：{}。如果其中任何主机运行的是 EbbTop 0.5.2 或更早版本，请在此次更新之前或之后尽快升级其代理。",
        "尚未回報：{}。如果其中任何主機執行的是 EbbTop 0.5.2 或更早版本，請在此次更新之前或之後儘快升級其代理程式。"
    ),

    // ---- Process table and detail pane -----------------------------------
    WaitingForData => ("waiting for data", "正在等待数据", "正在等待資料"),
    FilterHint => (
        "filter name / user / pid (/)",
        "筛选 名称 / 用户 / PID（/）",
        "篩選 名稱 / 使用者 / PID（/）"
    ),
    AccessFilterProcesses => ("Filter processes", "筛选进程", "篩選處理程序"),
    CountOf => ("{} of {}", "{} / {} 项", "{} / {} 項"),
    WorkloadChip => ("workload: {}", "工作负载：{}", "工作負載：{}"),
    AtTime => ("at {}", "时间 {}", "時間 {}"),
    ColPid => ("PID", "PID", "PID"),
    ColName => ("Name", "名称", "名稱"),
    ColUser => ("User", "用户", "使用者"),
    ColState => ("S", "S", "S"),
    ColCpuPct => ("CPU%", "CPU%", "CPU%"),
    ColMemPct => ("MEM%", "MEM%", "MEM%"),
    ColMem => ("MEM", "内存", "記憶體"),
    ColWorkload => ("Workload", "工作负载", "工作負載"),
    ThisHost => ("this host", "本机", "本機"),
    KillRootOwned => (
        "root-owned processes cannot be killed",
        "属于 root 的进程无法终止",
        "屬於 root 的處理程序無法終止"
    ),
    KillNoStartTimes => (
        "agent does not report process start times",
        "代理不报告进程启动时间",
        "代理程式未回報處理程序啟動時間"
    ),
    KillHintOnHost => ("terminate this process on {}", "在 {} 上终止此进程", "在 {} 上終止此處理程序"),
    KillHover => ("{} (pid {})", "{}（PID {}）", "{}（PID {}）"),
    BtnKill => ("Kill", "终止", "終止"),
    BtnCopy => ("Copy", "复制", "複製"),
    HoverCopyCommand => ("copy full command", "复制完整命令行", "複製完整命令列"),
    FactsThreads => ("threads {}", "线程 {}", "執行緒 {}"),
    FactsFds => ("fds {}", "文件描述符 {}", "檔案描述元 {}"),
    FactsPpid => ("ppid {}", "父进程 {}", "父處理程序 {}"),
    FactsCpu => ("cpu {}", "CPU 时间 {}", "CPU 時間 {}"),
    FactsVmem => ("vmem {}", "虚拟内存 {}", "虛擬記憶體 {}"),
    FactsShared => ("shared {}", "共享内存 {}", "共用記憶體 {}"),
    FactsReadWrite => ("r {} · w {}", "读 {} · 写 {}", "讀 {} · 寫 {}"),
    FactsRead => ("read {}", "读取 {}", "讀取 {}"),
    FactsWritten => ("written {}", "写入 {}", "寫入 {}"),
    FactsStarted => ("started {}", "启动于 {}", "啟動於 {}"),
    FactsCwd => ("cwd {}", "工作目录 {}", "工作目錄 {}"),
    FactsWorkload => ("workload {}", "工作负载 {}", "工作負載 {}"),
    ChildrenHeader => ("children:", "子进程：", "子處理程序："),
    MoreCount => ("+{} more", "另有 {} 个", "另有 {} 個"),
    ThreadHeader => ("TID Name S CPU", "TID 名称 S CPU", "TID 名稱 S CPU"),
    NoDetail => ("no detail", "无详细信息", "無詳細資訊"),
    DetailReadOnly => (
        "detail unavailable for a read-only paired token",
        "只读配对令牌无法查看详细信息",
        "唯讀配對權杖無法檢視詳細資訊"
    ),
    KillReadOnly => (
        "a read-only paired token cannot terminate processes",
        "只读配对令牌无法终止进程",
        "唯讀配對權杖無法終止處理程序"
    ),

    // ---- Connection state word -------------------------------------------
    ConnLive => ("LIVE", "实时", "即時"),
    ConnStale => ("STALE", "已过期", "已過期"),
    ConnConnecting => ("CONNECTING", "连接中", "連線中"),
    ConnDown => ("DOWN", "已断开", "已中斷"),

    // ---- Classified connection failures (English must equal core) --------
    ErrAuthRefusedHeadline => ("Closed right after the handshake", "握手后立即关闭", "握手後立即關閉"),
    ErrAuthRefusedNextAction => (
        "EbbTop infers this from one observation: the endpoint accepted the WebSocket handshake and closed at once. Both token carriers have already been tried where a token was supplied — the Authorization header and the legacy `?token=` query — so a refused token is only one possibility, not proof: another WebSocket service at that host and port can close the same way. Confirm the host and port point at the EbbTop agent (default port 45976) and confirm the agent version (`systemctl --user status ebbtop-agent` on the agent host): an agent older than 0.5.3 cannot read the header token and needs the legacy query carrier, which was also tried here before you re-pair. Only if the agent version and port are right, re-copy the token on the agent host (`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`), paste it again and Test; if both carriers still fail and the token is definitely the current one, the agent may have been reinstalled with a new token.",
        "EbbTop 只凭一次观察作出这一判断：端点接受了 WebSocket 握手后立即关闭。若提供了令牌，这里已经试过两种令牌载体——Authorization 标头和旧版 `?token=` 查询——因此令牌被拒绝只是可能之一，并非证据：该主机和端口上的其他 WebSocket 服务也可能这样关闭。请确认主机和端口指向的是 EbbTop 代理（默认端口 45976），并确认代理版本（在代理主机上运行 `systemctl --user status ebbtop-agent`）：早于 0.5.3 的代理无法读取标头令牌，需要旧版查询载体，在重新配对之前这里已经试过。只有在代理版本和端口都正确时，才在代理主机上重新复制令牌（`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`），再次粘贴并测试；如果两种载体都失败且令牌确定是最新的，代理可能已用新令牌重新安装。",
        "EbbTop 只憑一次觀察作出這項判斷：端點接受了 WebSocket 握手後立即關閉。若提供了權杖，這裡已經試過兩種權杖載體——Authorization 標頭和舊版 `?token=` 查詢——因此權杖被拒絕只是可能之一，並非證據：該主機和連接埠上的其他 WebSocket 服務也可能這樣關閉。請確認主機和連接埠指向的是 EbbTop 代理程式（預設連接埠 45976），並確認代理程式版本（在代理主機上執行 `systemctl --user status ebbtop-agent`）：早於 0.5.3 的代理程式無法讀取標頭權杖，需要舊版查詢載體，在重新配對之前這裡已經試過。只有在代理程式版本和連接埠都正確時，才在代理程式主機上重新複製權杖（`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`），再次貼上並測試；如果兩種載體都失敗且權杖確定是最新的，代理程式可能已用新權杖重新安裝。"
    ),
    ErrUnreachableHeadline => ("No route to the agent", "无法连接到代理", "無法連線到代理程式"),
    ErrUnreachableNextAction => (
        "Nothing is reachable at that address. Check the IP or hostname, that this computer is on the same private network or VPN as the agent, the port (default 45976), and that the agent is running (`systemctl --user is-active ebbtop-agent` on the agent host).",
        "该地址无法访问。请检查 IP 或主机名、这台计算机是否与代理在同一私有网络或 VPN 中、端口（默认 45976），以及代理是否正在运行（在代理主机上运行 `systemctl --user is-active ebbtop-agent`）。",
        "該位址無法連線。請檢查 IP 或主機名稱、這台電腦是否與代理程式在同一個私有網路或 VPN 中、連接埠（預設 45976），以及代理程式是否正在執行（在代理主機上執行 `systemctl --user is-active ebbtop-agent`）。"
    ),
    ErrTimeoutHeadline => ("No answer in time", "未及时收到响应", "未及時收到回應"),
    ErrTimeoutNextAction => (
        "The address did not answer in time. A firewall rule, a VPN that is down and a stopped agent all look like this. Confirm the IP, the private network or VPN, and the port; check `systemctl --user is-active ebbtop-agent` on the agent host; then Test again.",
        "该地址未及时响应。防火墙规则、VPN 断开和代理停止运行都会表现为这样。请确认 IP、私有网络或 VPN 以及端口；在代理主机上检查 `systemctl --user is-active ebbtop-agent`；然后重新测试。",
        "該位址未及時回應。防火牆規則、VPN 中斷和代理程式停止執行都會表現成這樣。請確認 IP、私有網路或 VPN 以及連接埠；在代理主機上檢查 `systemctl --user is-active ebbtop-agent`；然後重新測試。"
    ),
    ErrNotAgentHeadline => ("Not the EbbTop agent", "不是 EbbTop 代理", "不是 EbbTop 代理程式"),
    ErrNotAgentNextAction => (
        "Something answered, but it is not the EbbTop agent. Check the port (default 45976) and the path (`/ws`), and that nothing else is listening there. A bare hostname gets `ws://`, `:45976` and `/ws` added for you.",
        "有响应，但不是 EbbTop 代理。请检查端口（默认 45976）和路径（`/ws`），并确认没有其他服务在该处监听。只输入主机名时会自动补上 `ws://`、`:45976` 和 `/ws`。",
        "有回應，但不是 EbbTop 代理程式。請檢查連接埠（預設 45976）和路徑（`/ws`），並確認沒有其他服務在該處監聽。只輸入主機名稱時會自動補上 `ws://`、`:45976` 和 `/ws`。"
    ),
    ErrAmbiguousHeadline => ("Connection failed", "连接失败", "連線失敗"),
    ErrAmbiguousNextAction => (
        "The connection failed without a clear cause. Check the IP, the private network or VPN, the port, and the agent status (`systemctl --user is-active ebbtop-agent` on the agent host), then Test again.",
        "连接失败，原因不明。请检查 IP、私有网络或 VPN、端口以及代理状态（在代理主机上运行 `systemctl --user is-active ebbtop-agent`），然后重新测试。",
        "連線失敗，原因不明。請檢查 IP、私有網路或 VPN、連接埠以及代理程式狀態（在代理主機上執行 `systemctl --user is-active ebbtop-agent`），然後重新測試。"
    ),

    // ---- Canonical strings that must stay readable in every locale -------
    DetailPrefix => ("detail: {}", "详情：{}", "詳細資訊：{}"),
    TokenUnusual => (
        "token looks unusual: the agent token is 64 hex characters from ebbtop.token",
        "令牌格式异常：代理令牌是 ebbtop.token 中的 64 位十六进制字符",
        "權杖格式異常：代理程式權杖是 ebbtop.token 中的 64 位十六進位字元"
    ),
    // ---- Kill confirmation and outcome -----------------------------------
    KillTitle => ("Kill process", "终止进程", "終止處理程序"),
    KillConfirmBody => (
        r#"Send SIGTERM to "{}" (pid {})? {} will terminate this process. This cannot be undone."#,
        "向“{}”（PID {}）发送 SIGTERM？{} 将终止此进程，且无法撤销。",
        "向「{}」（PID {}）傳送 SIGTERM？{} 將終止此處理程序，且無法復原。"
    ),
    BtnSendTerm => ("Send TERM", "发送 TERM", "傳送 TERM"),
    BtnSendInt => ("Send INT", "发送 INT", "傳送 INT"),
    BtnCancel => ("Cancel", "取消", "取消"),
    KillSent => ("kill sent: pid {} {}", "已发送终止信号：PID {} {}", "已傳送終止訊號：PID {} {}"),
    KillUnavailable => (
        "kill unavailable: no client running",
        "无法终止：没有正在运行的客户端",
        "無法終止：沒有正在執行的用戶端"
    ),
    HostFallback => ("The server", "服务器", "伺服器"),

    // ---- Status-bar chrome ------------------------------------------------
    NoSource => ("no source", "无来源", "沒有來源"),
    Age => ("age {}", "已过 {}", "已過 {}"),
    // The age tooltip's lag fragment. English keeps the base `(lag N ms)`
    // parenthetical byte-for-byte; the translations keep the `ms` unit and the
    // number as data, and use the fullwidth parens the rest of the Chinese
    // tooltip uses.
    Lag => (" (lag {} ms)", "（延迟 {} ms）", "（延遲 {} ms）"),
    // The second placeholder is the diagnostic block, whose templates
    // (`DiagSampleTick` / `DiagSample`) already carry their own leading
    // newline; this template therefore adds none of its own. A newline here
    // would paint a blank line between the lag parenthetical and the sample
    // line, which the accepted base `3797eaf` never did (review round-2 F3).
    AgeHover => (
        "time since a new sample arrived, local clock{}{}",
        "距上次收到新采样的时间（本机时钟）{}{}",
        "距上次收到新取樣的時間（本機時鐘）{}{}"
    ),
    DiagSampleTick => (
        "\nsample {} · tick p95 {}{}",
        "\n采样 {} · 周期 p95 {}{}",
        "\n取樣 {} · 週期 p95 {}{}"
    ),
    DiagSample => ("\nsample {}", "\n采样 {}", "\n取樣 {}"),
    DiagReconnects => (" · reconnects {}", " · 重连 {} 次", " · 重新連線 {} 次"),
    DownRetry => ("{}; retry {}", "{}；{} 后重试", "{}；{} 後重試"),
    AttemptN => ("attempt {}", "第 {} 次尝试", "第 {} 次嘗試"),
    KillOk => ("kill {} {} sent", "已发送终止信号：PID {} {}", "已傳送終止訊號：PID {} {}"),
    KillRefused => ("kill {} refused: {}", "PID {} 终止被拒绝：{}", "PID {} 終止被拒絕：{}"),
    KillErrorFallback => ("error", "错误", "錯誤"),
    UpdateReadyBar => ("update {} ready", "更新 {} 已就绪", "更新 {} 已就緒"),
    BtnUpdate => ("Update", "更新", "更新"),
    UpdateCheckFailed => ("update check failed", "更新检查失败", "更新檢查失敗"),
    BtnSettings => ("Settings", "设置", "設定"),
    HoverOpenSettings => (
        "open Settings ({})",
        "打开设置（{}）",
        "開啟設定（{}）"
    ),
    ComboSource => ("source", "来源", "來源"),

    // ---- Top panels: CPU / GPU / memory / network / disk -----------------
    // Panel headers. English keeps the base build's lower-case titles
    // (`v cpu`), so no existing assertion or screenshot caption moves.
    PanelTitleCpu => ("cpu", "CPU", "CPU"),
    PanelTitleGpu => ("gpu", "GPU", "GPU"),
    PanelTitleMem => ("mem", "内存", "記憶體"),
    PanelTitleNet => ("net", "网络", "網路"),
    PanelTitleDisk => ("disk", "磁盘", "磁碟"),
    PanelTitleProc => ("proc", "进程", "處理程序"),
    PanelTitleProcDetail => ("proc-detail", "进程详情", "處理程序詳細資料"),
    PanelTitleWorkloads => ("workloads", "工作负载", "工作負載"),
    Cores => ("{} cores", "{} 个核心", "{} 個核心"),
    LoadAvg => ("load {} {} {}", "负载 {} {} {}", "負載 {} {} {}"),
    Uptime => ("up {}", "运行 {}", "執行 {}"),
    MeterUsed => ("Used", "已用", "已用"),
    MeterSwap => ("Swap", "交换", "置換"),
    MeterMeasuring => ("measuring", "正在测量", "正在測量"),
    LabelInterface => ("interface", "网络接口", "網路介面"),
    Peak => ("peak {}", "峰值 {}", "峰值 {}"),
    MeterLoadGpu => ("Load", "负载", "負載"),
    MeterVram => ("VRAM", "显存", "視訊記憶體"),
    // NVML v1 `used` includes the driver-reserved pool, so it can read
    // higher than nvidia-smi's "Used" (which excludes it) and matches btop;
    // the value itself is unchanged, only its definition is explained here.
    // zh strings reviewed 2026-12-13 by the DeepSeek reviewer proxy
    // (owner-requested native-review proxy); a human native speaker has not
    // yet confirmed them.
    HoverVram => (
        "NVML used memory including the driver-reserved pool. This can read higher than nvidia-smi's \"Used\", which excludes the reserved pool. It matches btop.",
        "NVML 已用显存，包括驱动程序保留的内存池。它的数值可能高于 nvidia-smi 的“Used”（不包括保留池），并与 btop 一致。",
        "NVML 已用視訊記憶體，包括驅動程式保留的記憶體池。它的數值可能高於 nvidia-smi 的「Used」（不包含保留池），並與 btop 一致。"
    ),
    ComboDisk => ("disk", "磁盘", "磁碟"),
    DiskAuto => ("auto", "自动", "自動"),

    // ---- Workload roll-up -------------------------------------------------
    ColPids => ("PIDs", "进程数", "處理程序數"),
    // The roll-up's memory columns are a SUM over the boundary's visible
    // processes, which is a different number from a container's own memory
    // accounting, so they do not reuse the process table's per-row MEM/MEM%.
    // Both stay canonical Latin tokens, like CPU% and MEM%: RSS is the unit
    // name, not prose, and translating it would widen a 64 pt column in one
    // locale only (`docs/l10n-scope.md`).
    ColWorkloadRss => ("RSS", "RSS", "RSS"),
    ColWorkloadRssPct => ("RSS%", "RSS%", "RSS%"),
    ColIoRead => ("IO read", "IO 读", "IO 讀"),
    ColIoWrite => ("IO write", "IO 写", "IO 寫"),
    // Process-table GPU columns (issue #143), appended after the IO pair.
    // Canonical Latin tokens, like CPU%/MEM%: `GPU%` and `VRAM` are unit
    // names, not prose, so translating them would only widen a fixed column.
    ColGpuPct => ("GPU%", "GPU%", "GPU%"),
    ColVram => ("VRAM", "VRAM", "VRAM"),
    // The tooltip (and AccessKit description) on both IO column headers. It has
    // to say three things a reader otherwise gets wrong: the counter is
    // block-layer bytes, it is what this process caused rather than what the
    // disk did, and an em dash is "this rate is unavailable" rather than
    // zero. Unavailable covers every absence the wire can carry — a refused
    // counter, a process the pass has not sampled yet, a counter that reset —
    // so the hover must not claim every gap is a permission denial. The
    // `io_rate` module doc is the long form of this.
    IoRateHover => (
        "Block-layer bytes per second this process caused: bytes it read from, or submitted to, the block layer. Not device throughput (one write to a mirrored or dm-stacked device is counted once here) and not syscall bytes (page-cache hits are not counted). An em dash means the rate is unavailable, not zero: the counter could not be read, the process was not yet sampled, or the counter reset.",
        "此进程引发的块层字节/秒：它从块层读取或提交给块层的字节。不是设备吞吐量（写入镜像或 dm 堆叠设备在此只计一次），也不是系统调用字节数（命中页缓存不计入）。显示为破折号表示该速率暂时无法取得，并非零：计数器无法读取、进程尚未采样，或计数器已重置。",
        "此行程引發的塊層位元組/秒：它從塊層讀取或提交給塊層的位元組。不是裝置吞吐量（寫入鏡像或 dm 堆疊裝置在此只計一次），也不是系統呼叫位元組數（命中頁快取不計入）。顯示為破折號表示該速率暫時無法取得，並非零：計數器無法讀取、行程尚未取樣，或計數器已重設。"
    ),
    // The two process-table GPU headers (issue #143). Both carry the limits
    // a reader otherwise gets wrong: NVML only reports processes that were
    // non-zero in the last ~1 s sample window, so a dash on a shown column is
    // "no GPU use reported in the window", not zero use; the values are
    // sampled, not additive across rows; and a forked process sharing a CUDA
    // context can report the same VRAM as its parent. NVIDIA only.
    GpuHover => (
        "GPU SM utilization of the dominant device for this process. NVML reports only processes that were non-zero during the last ~1 s sample window, so a dash means no GPU use was reported for this row in the window, not that the process never uses the GPU. Values are sampled and are not additive across rows. NVIDIA only.",
        "此进程主设备的 GPU SM 利用率。NVML 仅报告在最近约 1 秒采样窗口内非零的进程，因此破折号表示此行在该窗口内未报告 GPU 使用，而非该进程从不使用 GPU。数值是采样值，不能跨行相加。仅适用于 NVIDIA。",
        "此行程主裝置的 GPU SM 利用率。NVML 僅報告在最近約 1 秒取樣視窗內非零的行程，因此破折號表示此行在該視窗內未回報 GPU 使用，而非該行程從不使用 GPU。數值是取樣值，不能跨行相加。僅適用於 NVIDIA。"
    ),
    VramHover => (
        "VRAM used by this process, summed across devices. NVML reports only processes that were non-zero during the last ~1 s sample window, so a dash means no GPU use was reported for this row in the window, not that the process never uses the GPU. Values are sampled and are not additive across rows; a forked process sharing a CUDA context can report the same VRAM as its parent. NVIDIA only.",
        "此进程使用的显存（所有设备之和）。NVML 仅报告在最近约 1 秒采样窗口内非零的进程，因此破折号表示此行在该窗口内未报告 GPU 使用，而非该进程从不使用 GPU。数值是采样值，不能跨行相加；与父进程共享 CUDA 上下文的分叉进程可能报告与父进程相同的显存。仅适用于 NVIDIA。",
        "此行程使用的視訊記憶體（所有裝置之和）。NVML 僅報告在最近約 1 秒取樣視窗內非零的行程，因此破折號表示此行在該視窗內未回報 GPU 使用，而非該行程從不使用 GPU。數值是取樣值，不能跨行相加；與父行程共用 CUDA 上下文的分叉行程可能回報與父行程相同的視訊記憶體。僅適用於 NVIDIA。"
    ),
    // The roll-up's IO cells are a sum over the boundary's visible processes,
    // and only processes whose counters the kernel let us read contribute, so
    // the number is a floor rather than a total. Same shape as
    // `HoverWorkloadRss`: the header carries the explanation instead of the
    // title.
    HoverWorkloadIo => (
        "Sum over the processes in this workload whose IO counters could be read. A process the kernel refused is not counted, so this reads as a floor, not a total; an em dash means no process in the workload reported a rate.",
        "此工作负载中可读取 IO 计数器的进程之和。内核拒绝读取的进程不计入，因此这是下限而非总量；显示破折号表示该工作负载中没有任何进程报告速率。",
        "此工作負載中可讀取 IO 計數器的行程之和。核心拒絕讀取的行程不計入，因此這是下限而非總量；顯示破折號表示該工作負載中沒有任何行程回報速率。"
    ),
    // The tooltip (and AccessKit description) on the roll-up heading and on
    // both memory column headers: what the number is, and why it disagrees with
    // the container runtime's total. It is a hover/description rather than
    // extra title text because a long title at 960 px runs under a centred
    // Settings window, which the a11y render test (correctly) flags.
    HoverWorkloadRss => (
        "Process RSS sum: the summed resident set of the visible processes in this cgroup boundary. Shared pages are counted once per process, and helper processes outside the boundary are not counted, so this total can read higher or lower than the container's own memory.",
        "进程常驻内存（RSS）总和：此 cgroup 边界内可见进程的常驻内存之和。共享内存页按每个进程分别计算，边界之外的辅助进程不计入，因此该总和可能高于或低于容器自身的内存用量。",
        "處理程序常駐記憶體（RSS）總和：此 cgroup 邊界內可見處理程序的常駐記憶體之和。共用的記憶體分頁依每個處理程序分別計算，邊界之外的輔助處理程序不計入，因此該總和可能高於或低於容器本身的記憶體用量。"
    ),
    HoverContainerCreated => ("created {}", "创建于 {}", "建立於 {}"),
    HoverUnresolvedContainer => (
        "name not resolved yet; the runtime did not report this container",
        "尚未解析名称：容器运行时未报告此容器",
        "尚未解析名稱：容器執行環境未回報此容器"
    ),
    HoverClearWorkload => (
        "clear the workload filter",
        "清除工作负载筛选",
        "清除工作負載篩選"
    ),
    AccessClearWorkload => ("Clear workload filter", "清除工作负载筛选", "清除工作負載篩選"),

    // ---- Pinned process row ----------------------------------------------
    HoverPinProcess => (
        "pin this process to the top of the table",
        "将此进程固定在表格顶部",
        "將此處理程序固定在表格頂端"
    ),
    HoverUnpinProcess => (
        "unpin this process",
        "取消固定此进程",
        "取消固定此處理程序"
    ),
    BtnPinProcess => ("Pin", "固定", "固定"),
    BtnUnpinProcess => ("Unpin", "取消固定", "取消固定"),
    PinnedChip => ("pinned {}", "已固定 {}", "已固定 {}"),
    PinnedGone => ("pinned {} (gone)", "已固定 {}（已退出）", "已固定 {}（已結束）"),

    // ---- Update dialog (updater builds only) -----------------------------
    UpdateAvailTitle => ("Update available", "有可用更新", "有可用更新"),
    UpdateDownloadingTitle => ("Downloading update", "正在下载更新", "正在下載更新"),
    UpdateRestartTitle => ("Restart to update", "重启以更新", "重新啟動以更新"),
    UpdateFailedTitle => ("Update failed", "更新失败", "更新失敗"),
    UpdateAvailBody => (
        "EbbTop {} is available (you have {}).",
        "EbbTop {} 已发布（当前版本 {}）。",
        "EbbTop {} 已發布（目前版本 {}）。"
    ),
    BtnDownload => ("Download update", "下载更新", "下載更新"),
    BtnLater => ("Later", "稍后", "稍後"),
    UpdateDownloadingBody => (
        "Downloading EbbTop {}… {} MB so far.",
        "正在下载 EbbTop {}… 已完成 {} MB。",
        "正在下載 EbbTop {}… 已完成 {} MB。"
    ),
    UpdateReadyBody => (
        "EbbTop {} is downloaded and verified.",
        "EbbTop {} 已下载并校验通过。",
        "EbbTop {} 已下載並驗證通過。"
    ),
    BtnRestartUpdate => ("Restart to update", "重启以更新", "重新啟動以更新"),
    UpdateFailedBody => ("Update failed: {}", "更新失败：{}", "更新失敗：{}"),
    BtnCheckAgain => ("Check again", "重新检查", "重新檢查"),

    // ---- Discovery scanner and pairing-code prompt -----------------------
    ScanCancel => ("Cancel scan", "取消扫描", "取消掃描"),
    ScanningSegment => ("scanning this network segment…", "正在扫描此网段…", "正在掃描此網段…"),
    BtnFindAgents => ("Find agents on this network", "查找此网络中的代理", "尋找此網路中的代理程式"),
    HoverFindAgents => (
        "UDP broadcast plus any typed or Tailscale-peer targets, cancellable",
        "UDP 广播探测，加上手动输入或 Tailscale 对等目标，可取消",
        "UDP 廣播探測，加上手动輸入或 Tailscale 對等目標，可取消"
    ),
    ScanScopeNote => (
        "Broadcast finds agents on this segment only: it does not cross routers, VLANs or a VPN/tailnet. For a tailnet, VPN or another subnet, type an address or small network below (e.g. 100.64.1.20 or 100.64.1.0/26) — online Tailscale peers are probed too — then Find agents again.",
        "广播只能找到本网段的代理：无法穿过路由器、VLAN 或 VPN/tailnet。若目标在 tailnet、VPN 或其他子网，请在下方输入地址或小网段（例如 100.64.1.20 或 100.64.1.0/26）——在线的 Tailscale 对等节点也会探测——然后再次查找代理。",
        "廣播只能找到本網段的代理程式：無法穿過路由器、VLAN 或 VPN/tailnet。若目標在 tailnet、VPN 或其他子網段，請在下方輸入位址或小網段（例如 100.64.1.20 或 100.64.1.0/26）——線上的 Tailscale 對等節點也會探測——然後再次尋找代理程式。"
    ),
    LabelProbeTarget => ("Address/network to probe", "要探测的地址/网段", "要探測的位址/網段"),
    HintProbeTarget => (
        "optional — e.g. 100.64.1.20 or 100.64.1.0/26",
        "可选 — 例如 100.64.1.20 或 100.64.1.0/26",
        "可選 — 例如 100.64.1.20 或 100.64.1.0/26"
    ),
    BadProbeTarget => ("cannot probe that target: {}", "无法探测该目标：{}", "無法探測該目標：{}"),
    TailnetPeersNote => (
        "including {} Tailscale peer(s)",
        "包括 {} 个 Tailscale 对等节点",
        "包括 {} 個 Tailscale 對等節點"
    ),
    BtnUseThisHost => ("Use this host", "使用此主机", "使用此主機"),
    HoverUseThisHost => (
        "pick this agent and pair with a code",
        "选择此代理并用配对码配对",
        "選擇此代理程式並用配對碼配對"
    ),
    NoAgentAnswered => (
        "No agent answered. Check that the host runs the agent with discovery enabled (EBBTOP_AGENT_DISCOVERY is on by default), that its firewall allows UDP 45978, or enter the address yourself below. If you typed an address to probe, its firewall must allow UDP 45978 as well as TCP 45976.",
        "没有代理响应。请检查主机是否启用了发现功能来运行代理（EBBTOP_AGENT_DISCOVERY 默认开启）、其防火墙是否允许 UDP 45978，或在下方自己输入地址。若您输入了要探测的地址，其防火墙必须同时允许 UDP 45978 和 TCP 45976。",
        "沒有代理程式回應。請確認主機是否啟用探索功能執行代理程式（EBBTOP_AGENT_DISCOVERY 預設開啟）、其防火牆是否允許 UDP 45978，或在下方自行輸入位址。若您輸入了要探測的位址，其防火牆必須同時允許 UDP 45978 與 TCP 45976。"
    ),
    CoachRunOnHost => ("On the agent host, run:", "在代理主机上运行：", "在代理程式主機上執行："),
    BtnCopyPairCommand => ("Copy command", "复制命令", "複製命令"),
    CoachCopied => ("copied", "已复制", "已複製"),
    CoachCauseSegment => (
        "Another segment or tailnet: broadcast cannot reach it. Type the address or network to probe above, choose a Tailscale peer if one is listed, or use the manual address below.",
        "主机在其他网段或 tailnet：广播无法到达。请在上方输入要探测的地址或网段、选择列出的 Tailscale 对等节点，或使用下方手动地址。",
        "主機在其他網段或 tailnet：廣播無法送達。請在上方輸入要探測的位址或網段、選擇列出的 Tailscale 對等節點，或使用下方手動位址。"
    ),
    CoachCauseFirewall => (
        "UDP 45978 blocked on the agent host: allow it, or use the manual address below.",
        "代理主机的 UDP 45978 被阻止：请放行，或在下方手动输入地址。",
        "代理程式主机的 UDP 45978 遭封鎖：請放行，或在下方手動輸入位址。"
    ),
    CoachCauseInstall => (
        "Agent not installed or not running: install it on that host first.",
        "代理未安装或未运行：请先在该主机上安装。",
        "代理程式未安裝或未執行：請先於該主機安裝。"
    ),
    CoachManualOk => (
        "Manual address and token work without discovery.",
        "手动输入地址和令牌无需发现即可工作。",
        "手動輸入位址與權杖無需探索即可運作。"
    ),
    ScanStartFailed => ("could not start the scan: {}", "无法开始扫描：{}", "無法開始掃描：{}"),
    PairWith => ("Pair with {}", "与 {} 配对", "與 {} 配對"),
    PairCodeHint => (
        "{} — run `ebbtop-agent --pair` on that host for a 6-digit code (about 5 minutes, one use).",
        "{} — 在该主机上运行 `ebbtop-agent --pair` 获取 6 位配对码（约 5 分钟有效，仅可使用一次）。",
        "{} — 在該主機上執行 `ebbtop-agent --pair` 取得 6 位數配對碼（約 5 分鐘有效，僅可使用一次）。"
    ),
    LabelPairingCode => ("Pairing code", "配对码", "配對碼"),
    HintSixDigits => ("6 digits", "6 位数字", "6 位數字"),
    BtnPair => ("Pair", "配对", "配對"),
    HoverPairExchange => (
        "exchange the code for a read-only token on that host",
        "用配对码换取该主机上的只读令牌",
        "用配對碼換取該主機上的唯讀權杖"
    ),
    PairBusy => ("asking the host for a token…", "正在向主机申请令牌…", "正在向主機申請權杖…"),
    PairAddrBad => ("cannot pair with this address: {}", "无法与此地址配对：{}", "無法與此位址配對：{}"),
    PairStartFailed => ("could not start the exchange: {}", "无法开始配对交换：{}", "無法開始配對交換：{}"),
    // ---- Connection-time network guidance --------------------------------
    // Three strings, two drawn per surface: the shipped-transport fact is
    // always shown, and the address picks the second line. `ebbtop-core` builds
    // `tokio-tungstenite` with its default `connect`/`handshake` features and no
    // TLS backend, so a `wss://` address cannot be *monitored* at all
    // (`TlsFeatureNotEnabled`); the only TLS-capable hop is pairing, which goes
    // over `https://` through `reqwest` with rustls. The `wss://` line says that
    // instead of promising encryption, and the plain line names the
    // VPN/tailnet case plus what a shared LAN exposes (token *and* pairing
    // code). No local check can tell a VPN from an office LAN, so the wording
    // asks the reader to match their own network; it never claims safety.
    // Wording is kept to two short sentences per line: the wizard is a fixed
    // 560 pt window, so every extra clause is another wrapped row at 480x420.
    NetNoteTransport => (
        "Plain ws:// with the token in the handshake Authorization header. No TLS in this build: the client and the agent both lack it, so wss:// cannot connect.",
        "明文 ws://，令牌通过握手 Authorization 头发送。本构建没有 TLS：客户端与代理都没有，因此无法连接 wss://。",
        "明文 ws://，權杖透過握手 Authorization 標頭傳送。本組建沒有 TLS：用戶端與代理程式都沒有，因此無法連線 wss://。"
    ),
    NetNotePrivate => (
        "A VPN or tailnet tunnel protects this; on a shared LAN (office, hotel, cafe) anyone on that segment can read the token and the pairing code.",
        "在加密的 VPN 或 tailnet 中由隧道保护；在共享局域网（办公室、酒店、咖啡馆）中，同网段的任何人都能读取令牌和配对码。",
        "在加密的 VPN 或 tailnet 中由通道保護；在共用區域網路（辦公室、飯店、咖啡廳）中，同網段的任何人都能讀取權杖和配對碼。"
    ),
    NetNoteWss => (
        "wss:// is not supported for monitoring: the client has no TLS feature, so it cannot open that socket. Pairing is the only TLS hop \u{2014} a wss:// address pairs over https:// \u{2014} then the monitor needs a plain ws:// address on a VPN or tailnet.",
        "本构建不支持用 wss:// 监控：客户端没有 TLS 功能，无法建立该连接。配对是唯一支持 TLS 的环节——wss:// 地址通过 https:// 配对——随后的监控仍需 VPN 或 tailnet 上的明文 ws:// 地址。",
        "本組建不支援以 wss:// 監控：用戶端沒有 TLS 功能，無法建立該連線。配對是唯一支援 TLS 的環節——wss:// 位址透過 https:// 配對——隨後的監控仍需 VPN 或 tailnet 上的明文 ws:// 位址。"
    ),
    // ---- Classified pairing failures (English must equal core) -----------
    PairNoPendingCodeHeadline => (
        "No pairing code is waiting on that host",
        "该主机上没有等待中的配对码",
        "該主機上沒有等待中的配對碼"
    ),
    PairNoPendingCodeNextAction => (
        "Run `ebbtop-agent --pair` on the agent host to mint a code, then enter it here within about five minutes. A code is single use: if you already paired with it, this is expected and no action is needed beyond pairing again only if you need another client.",
        "请在代理主机上运行 `ebbtop-agent --pair` 生成配对码，然后在约五分钟内在此输入。配对码只能使用一次：如果你已经用它配对过，这是正常现象，除非还需要为另一个客户端配对，否则无需再操作。",
        "請在代理主機上執行 `ebbtop-agent --pair` 產生配對碼，然後在約五分鐘內在此輸入。配對碼只能使用一次：如果你已經用它配對過，這是正常現象，除非還需要為另一個用戶端配對，否則無需再操作。"
    ),
    PairInvalidCodeHeadline => ("Pairing code not accepted", "配对码未被接受", "配對碼未被接受"),
    PairInvalidCodeNextAction => (
        "Re-type the six digits exactly as the agent host printed them. Five wrong guesses from this address lock this address out for that code (the code itself stays valid for other addresses): if you have already tried several, wait for the code to expire or run `ebbtop-agent --pair` on the host for a new one.",
        "请按代理主机打印的六位数字原样重新输入。同一地址猜错五次后，该地址将被锁定而无法再试此配对码（配对码本身对其他地址仍有效）：如果已经试过几次，请等待配对码过期，或在主机上运行 `ebbtop-agent --pair` 获取新的配对码。",
        "請按代理主機列印的六位數字原樣重新輸入。同一位址猜錯五次後，該位址將被鎖定而無法再試此配對碼（配對碼本身對其他位址仍有效）：如果已經試過幾次，請等待配對碼過期，或在主機上執行 `ebbtop-agent --pair` 取得新的配對碼。"
    ),
    PairExpiredCodeHeadline => ("Pairing code expired", "配对码已过期", "配對碼已過期"),
    PairExpiredCodeNextAction => (
        "Codes last about five minutes. Run `ebbtop-agent --pair` on the agent host for a fresh code and enter it straight away.",
        "配对码有效期约五分钟。请在代理主机上运行 `ebbtop-agent --pair` 获取新配对码，并立即输入。",
        "配對碼有效期約五分鐘。請在代理主機上執行 `ebbtop-agent --pair` 取得新配對碼，並立即輸入。"
    ),
    PairLockedOutHeadline => ("Too many wrong codes", "配对码错误次数过多", "配對碼錯誤次數過多"),
    PairLockedOutNextAction => (
        "This address has used its five tries for that code, so the host refuses further attempts from here (the deliberate brute-force limit); the code itself may still work from another address or device. Wait for it to expire, pair from another address, or run `ebbtop-agent --pair` on the agent host for a new code.",
        "该地址针对此配对码的五次尝试已用完，主机将拒绝该地址的后续尝试（这是有意的防暴力破解限制）；配对码本身可能仍可从其他地址或设备使用。请等待其过期、从其他地址配对，或在代理主机上运行 `ebbtop-agent --pair` 获取新的配对码。",
        "該位址針對此配對碼的五次嘗試已用完，主機將拒絕該位址的後續嘗試（這是有意的防暴力破解限制）；配對碼本身可能仍可從其他位址或裝置使用。請等待其過期、從其他位址配對，或在代理主機上執行 `ebbtop-agent --pair` 取得新的配對碼。"
    ),
    PairRateLimitedHeadline => (
        "Host asked to slow down",
        "主机要求放慢请求速度",
        "主機要求放慢請求速度"
    ),
    PairRateLimitedNextAction => (
        "Wait a few seconds, then enter the same code again. The host limits how often pairing requests can arrive; nothing is wrong with the code itself.",
        "请等待几秒钟，然后再次输入同一个配对码。主机限制了配对请求的频率；配对码本身没有问题。",
        "請等待幾秒鐘，然後再次輸入同一個配對碼。主機限制了配對請求的頻率；配對碼本身沒有問題。"
    ),
    PairBadRequestHeadline => (
        "The host did not understand the pairing request",
        "主机无法理解该配对请求",
        "主機無法理解該配對請求"
    ),
    PairBadRequestNextAction => (
        "The host answered, but refused the request shape. Confirm the address is the EbbTop agent (default port 45976) and that its version supports pairing (0.2.9 or newer); an older agent has no `/pair`, so paste its token instead.",
        "主机有响应，但拒绝了请求格式。请确认地址是 EbbTop 代理（默认端口 45976），且其版本支持配对（0.2.9 或更新）；较旧的代理没有 `/pair`，请改为粘贴其令牌。",
        "主機有回應，但拒絕了請求格式。請確認位址是 EbbTop 代理程式（預設連接埠 45976），且其版本支援配對（0.2.9 或更新）；較舊的代理程式沒有 `/pair`，請改為貼上其權杖。"
    ),
    PairUnreachableHeadline => ("No route to the host", "无法连接到主机", "無法連線到主機"),
    PairUnreachableNextAction => (
        "Nothing is reachable at that address. Check the host, that this computer is on the same private network or VPN as the agent, the port (default 45976), and that the agent is running (`systemctl --user is-active ebbtop-agent` on the host).",
        "该地址无法访问。请检查主机、这台计算机是否与代理在同一私有网络或 VPN 中、端口（默认 45976），以及代理是否正在运行（在主机上运行 `systemctl --user is-active ebbtop-agent`）。",
        "該位址無法連線。請檢查主機、這台電腦是否與代理程式在同一個私有網路或 VPN 中、連接埠（預設 45976），以及代理程式是否正在執行（在主機上執行 `systemctl --user is-active ebbtop-agent`）。"
    ),
    PairTimeoutHeadline => ("The host did not answer in time", "主机未及时响应", "主機未及時回應"),
    PairTimeoutNextAction => (
        "The host did not answer in time. A firewall, a VPN that is down and a stopped agent all look like this. Confirm the host and port, check `systemctl --user is-active ebbtop-agent` on the host, then pair again.",
        "主机未及时响应。防火墙、VPN 断开和代理停止运行都会表现为这样。请确认主机和端口，在主机上检查 `systemctl --user is-active ebbtop-agent`，然后重新配对。",
        "主機未及時回應。防火牆、VPN 中斷和代理程式停止執行都會表現成這樣。請確認主機和連接埠，在主機上檢查 `systemctl --user is-active ebbtop-agent`，然後重新配對。"
    ),
    PairNotAgentHeadline => ("Not the EbbTop agent", "不是 EbbTop 代理", "不是 EbbTop 代理程式"),
    PairNotAgentNextAction => (
        "Something answered, but not the EbbTop agent. Check the port (default 45976) and that nothing else is listening there; a bare hostname gets `:45976` added.",
        "有响应，但不是 EbbTop 代理。请检查端口（默认 45976），并确认没有其他服务在该处监听；只输入主机名时会自动补上 `:45976`。",
        "有回應，但不是 EbbTop 代理程式。請檢查連接埠（預設 45976），並確認沒有其他服務在該處監聽；只輸入主機名稱時會自動補上 `:45976`。"
    ),
    PairAmbiguousHeadline => ("Pairing failed", "配对失败", "配對失敗"),
    PairAmbiguousNextAction => (
        "The exchange failed without a clear cause. Check the host, the port (default 45976) and the agent status (`systemctl --user is-active ebbtop-agent` on the host), then try again — or paste the agent token instead.",
        "配对交换失败，原因不明。请检查主机、端口（默认 45976）和代理状态（在主机上运行 `systemctl --user is-active ebbtop-agent`），然后重试 — 或改为粘贴代理令牌。",
        "配對交換失敗，原因不明。請檢查主機、連接埠（預設 45976）和代理程式狀態（在主機上執行 `systemctl --user is-active ebbtop-agent`），然後重試 — 或改為貼上代理程式權杖。"
    ),

    // ---- GUI-facing support / log actions and their notes ----------------
    SupportCopiedSaved => (
        "support summary copied (saved to {})",
        "支持摘要已复制（已保存到 {}）",
        "支援摘要已複製（已儲存至 {}）"
    ),
    SupportCopied => (
        "support summary copied to the clipboard",
        "支持摘要已复制到剪贴板",
        "支援摘要已複製到剪貼板"
    ),
    LogsNoDataDir => (
        "no data directory for the log",
        "日志没有可用的数据目录",
        "記錄檔沒有可用的資料目錄"
    ),
    LogsRunFailed => ("could not run {}: {}", "无法运行 {}：{}", "無法執行 {}：{}"),

    // ---- Bundled font license notice (Settings > Display) ----------------
    NoticeTitle => ("Fonts and license", "字体与许可证", "字型與授權"),
    NoticeHeading => (
        "Bundled fonts and their license",
        "内置字体及其许可证",
        "內建字型及其授權"
    ),
    NoticeIntro => (
        "EbbTop bundles two regional Chinese fonts so Chinese interface text and Chinese host and process names render offline. Both are unmodified upstream files under the SIL Open Font License 1.1.",
        "EbbTop 内置两款中文区域字体，使中文界面文本以及中文主机名和进程名都能离线正常显示。两者均为未修改的上游文件，采用 SIL 开放字体许可证 1.1。",
        "EbbTop 內建兩款中文區域字型，讓中文介面文字以及中文主機名稱和處理程序名稱都能離線正常顯示。兩者皆為未修改的上游檔案，採用 SIL 開放字型授權 1.1。"
    ),
    NoticeFontSc => (
        "Noto Sans SC (Simplified Chinese), version 2.004 — © 2014-2021 Adobe (http://www.adobe.com/).",
        "Noto Sans SC（简体中文）2.004 版 — © 2014-2021 Adobe（http://www.adobe.com/）。",
        "Noto Sans SC（簡體中文）2.004 版 — © 2014-2021 Adobe（http://www.adobe.com/）。"
    ),
    NoticeFontTc => (
        "Noto Sans TC (Traditional Chinese), version 2.004 — © 2014-2021 Adobe (http://www.adobe.com/).",
        "Noto Sans TC（繁体中文·台湾）2.004 版 — © 2014-2021 Adobe（http://www.adobe.com/）。",
        "Noto Sans TC（繁體中文·台灣）2.004 版 — © 2014-2021 Adobe（http://www.adobe.com/）。"
    ),
    NoticeLicenseLabel => (
        "SIL Open Font License 1.1 (full text)",
        "SIL 开放字体许可证 1.1（全文）",
        "SIL 開放字型授權 1.1（全文）"
    ),

    // ---- Spike observations (#137) ---------------------------------------
    // The status-bar entry and its on-demand panel. Every number, process
    // name and workload key is painted verbatim; these are the fixed words.
    BtnSpikes => ("Spikes", "尖峰", "尖峰"),
    SpikeHover => (
        "recorded CPU observations for this host (operator token only)",
        "此主机记录的 CPU 观测（仅限操作员令牌）",
        "此主機記錄的 CPU 觀測（僅限操作員權杖）"
    ),
    SpikeTitle => ("Spike observations", "尖峰观测", "尖峰觀測"),
    SpikeQuerying => ("querying the host…", "正在查询主机…", "正在查詢主機…"),
    SpikeRefresh => ("Refresh", "刷新", "重新整理"),
    SpikeClose => ("Close", "关闭", "關閉"),
    SpikeReadOnly => (
        "observations need the operator token for this host",
        "观测需要此主机的操作员令牌",
        "觀測需要此主機的操作員權杖"
    ),
    SpikeUnsupported => (
        "this agent does not support spike observations",
        "此代理不支持尖峰观测",
        "此代理程式不支援尖峰觀測"
    ),
    SpikeUnsupportedHint => (
        "update the agent to read its observations",
        "更新代理以读取其观测",
        "更新代理程式以讀取其觀測"
    ),
    SpikeFailed => ("observations query failed: {}", "观测查询失败：{}", "觀測查詢失敗：{}"),
    SpikeRecording => ("recording {}", "记录 {}", "記錄 {}"),
    SpikeRecordingOn => ("on", "开启", "開啟"),
    SpikeRecordingOff => ("off", "关闭", "關閉"),
    SpikeBounds => (
        "retained up to {} span and {} bytes",
        "最多保留 {} 时长和 {} 字节",
        "最多保留 {} 時長和 {} 位元組"
    ),
    SpikeCoverage => (
        "coverage {} → {} ({} samples)",
        "覆盖 {} → {}（{} 个样本）",
        "涵蓋 {} → {}（{} 個樣本）"
    ),
    SpikeNoCoverage => ("no samples retained", "没有保留样本", "沒有保留樣本"),
    SpikeGaps => ("{} coverage gaps", "{} 个覆盖缺口", "{} 個涵蓋缺口"),
    SpikeGapLine => ("gap {} → {}", "缺口 {} → {}", "缺口 {} → {}"),
    SpikeGapMore => ("+{} more gaps", "另有 {} 个缺口", "另有 {} 個缺口"),
    SpikeTruncated => (
        "raw tail truncated: showing {} of {} records; peaks use the whole file",
        "原始记录尾部已截断：显示 {} / {} 条；峰值按整个文件计算",
        "原始記錄尾部已截斷：顯示 {} / {} 條；峰值依整個檔案計算"
    ),
    SpikeUnreadable => (
        "{} unreadable record line(s) skipped",
        "已跳过 {} 行无法读取的记录",
        "已略過 {} 行無法讀取的記錄"
    ),
    SpikeIdentities => ("identities ({})", "身份（{}）", "身分（{}）"),
    SpikeNoCulprit => ("cannot establish a culprit", "无法确定元凶", "無法確定元凶"),
    SpikeOffNoData => (
        "recording is off and no history is retained",
        "记录已关闭，没有保留历史",
        "記錄已關閉，沒有保留歷史"
    ),
    SpikeNoDataOn => (
        "nothing was recorded while recording is on",
        "记录开启时没有记录到任何内容",
        "記錄開啟時沒有記錄到任何內容"
    ),
    SpikeEqualPeaks => (
        "the strongest peak is tied at {} ticks; this data cannot name one culprit",
        "最强峰值以 {} 个 tick 并列；此数据无法确定唯一元凶",
        "最強峰值以 {} 個 tick 並列；此資料無法確定唯一元凶"
    ),
    SpikeCulprit => (
        "strongest recorded peak: {} (pid {}, start {})",
        "记录到的最强峰值：{}（进程 {}，启动 {}）",
        "記錄到的最強峰值：{}（處理程序 {}，啟動 {}）"
    ),
    SpikeSelectHint => ("select a row for details", "选择一行查看详情", "選擇一列檢視詳細資料"),
    SpikeDetails => ("selected identity", "选中的身份", "選取的身分"),
    SpikePidStart => ("pid {} · start {}", "进程 {} · 启动 {}", "處理程序 {} · 啟動 {}"),
    SpikeSpan => ("span {} → {}", "时间跨度 {} → {}", "時間跨度 {} → {}"),
    SpikeSamples => ("{} samples", "{} 个样本", "{} 個樣本"),
    SpikePeak => (
        "{}% of one core over {} ms",
        "单核 {}%（历时 {} 毫秒）",
        "單核 {}%（歷時 {} 毫秒）"
    ),
    SpikePeakNone => (
        "fewer than 2 samples — no rate",
        "少于 2 个样本 — 无法计算速率",
        "少於 2 個樣本 — 無法計算速率"
    ),
    SpikeBlindSpot => (
        "sampling is 1 Hz, so a sub-second spike can be missing",
        "采样频率为 1 Hz，亚秒级尖峰可能缺失",
        "取樣頻率為 1 Hz，次秒級尖峰可能缺失"
    ),
    SpikeComm => ("comm {}", "命令名 {}", "命令名稱 {}"),
    SpikeRss => ("RSS {} → {}", "常驻内存 {} → {}", "常駐記憶體 {} → {}"),
    SpikeRawRecords => (
        "raw records for this identity ({})",
        "此身份的原始记录（{}）",
        "此身分的原始記錄（{}）"
    ),
    SpikeNoRawRecords => (
        "no raw records for this identity in this reply (tail truncated or it ended earlier)",
        "此回复中没有该身份的原始记录（尾部已截断或它更早结束）",
        "此回覆中沒有該身分的原始記錄（尾部已截斷或它更早結束）"
    ),
    SpikeRecordLine => (
        "{} · {} ticks · {} KiB",
        "时间 {} · {} tick · {} KiB",
        "時間 {} · {} tick · {} KiB"
    ),
}

/// The localized text for `key` in `locale`. All three locales are complete at
/// compile time, so this never falls back per string; the English default only
/// applies when the *locale* is unknown (see [`Locale::from_config`]).
pub fn text(locale: Locale, key: Key) -> &'static str {
    let e = entry(key);
    match locale {
        Locale::English => e.en,
        Locale::ZhHansCn => e.sc,
        Locale::ZhHantTw => e.tc,
    }
}

/// `text` with `{}` placeholders filled left to right. Panics on an argument
/// count that does not match the template — a programming error the
/// placeholder-parity test rules out for every key × locale.
pub fn fmt(locale: Locale, key: Key, args: &[&str]) -> String {
    let template = text(locale, key);
    let parts: Vec<&str> = template.split("{}").collect();
    assert_eq!(
        parts.len() - 1,
        args.len(),
        "placeholder/argument mismatch for {key:?} in {locale}"
    );
    let mut out = String::with_capacity(template.len() + 16 * args.len());
    for (i, part) in parts.iter().enumerate() {
        out.push_str(part);
        if let Some(a) = args.get(i) {
            out.push_str(a);
        }
    }
    out
}

/// Headline and next action for a classified failure, keyed by the stable
/// `ProbeFailure` variant — never by matching English prose.
pub fn failure_keys(kind: ebbtop_core::client::ProbeFailure) -> (Key, Key) {
    use ebbtop_core::client::ProbeFailure as P;
    match kind {
        P::AuthRefused => (Key::ErrAuthRefusedHeadline, Key::ErrAuthRefusedNextAction),
        P::Unreachable => (Key::ErrUnreachableHeadline, Key::ErrUnreachableNextAction),
        P::Timeout => (Key::ErrTimeoutHeadline, Key::ErrTimeoutNextAction),
        P::NotAgent => (Key::ErrNotAgentHeadline, Key::ErrNotAgentNextAction),
        P::Ambiguous => (Key::ErrAmbiguousHeadline, Key::ErrAmbiguousNextAction),
    }
}

/// Localized headline for a classified failure.
pub fn failure_headline(locale: Locale, d: &ebbtop_core::client::Diagnosis) -> &'static str {
    text(locale, failure_keys(d.kind).0)
}

/// Localized next action for a classified failure.
pub fn failure_next_action(locale: Locale, d: &ebbtop_core::client::Diagnosis) -> &'static str {
    text(locale, failure_keys(d.kind).1)
}

/// Headline and next action for a classified *pairing* failure, keyed by the
/// stable `PairFailure` variant — the pairing flow's equivalent of
/// [`failure_keys`], so a new failure class cannot silently skip translation.
pub fn pair_failure_keys(kind: ebbtop_core::pairing::PairFailure) -> (Key, Key) {
    use ebbtop_core::pairing::PairFailure as P;
    match kind {
        P::NoPendingCode => (
            Key::PairNoPendingCodeHeadline,
            Key::PairNoPendingCodeNextAction,
        ),
        P::InvalidCode => (Key::PairInvalidCodeHeadline, Key::PairInvalidCodeNextAction),
        P::ExpiredCode => (Key::PairExpiredCodeHeadline, Key::PairExpiredCodeNextAction),
        P::LockedOut => (Key::PairLockedOutHeadline, Key::PairLockedOutNextAction),
        P::RateLimited => (Key::PairRateLimitedHeadline, Key::PairRateLimitedNextAction),
        P::BadRequest => (Key::PairBadRequestHeadline, Key::PairBadRequestNextAction),
        P::Unreachable => (Key::PairUnreachableHeadline, Key::PairUnreachableNextAction),
        P::Timeout => (Key::PairTimeoutHeadline, Key::PairTimeoutNextAction),
        P::NotAgent => (Key::PairNotAgentHeadline, Key::PairNotAgentNextAction),
        P::Ambiguous => (Key::PairAmbiguousHeadline, Key::PairAmbiguousNextAction),
    }
}

/// Localized headline for a classified pairing failure.
pub fn pair_failure_headline(locale: Locale, e: &ebbtop_core::pairing::PairError) -> &'static str {
    text(locale, pair_failure_keys(e.kind).0)
}

/// Localized next action for a classified pairing failure.
pub fn pair_failure_next_action(
    locale: Locale,
    e: &ebbtop_core::pairing::PairError,
) -> &'static str {
    text(locale, pair_failure_keys(e.kind).1)
}

// ------------------------------------------------------------------ fonts ---

/// Font definitions for `locale`: the shipped set (`epaint_default_fonts`:
/// Hack, Ubuntu-Light, NotoEmoji, emoji-icon-font) untouched and first, with
/// the two bundled CJK faces appended as fallbacks for both families. The
/// locale only decides which regional face is tried first; both are present in
/// every locale, so a Traditional-only codepoint inside a process name still
/// renders in the Simplified locale and vice versa. Raw host/process text is
/// never translated, so this is what keeps it from turning into tofu.
pub fn font_definitions(locale: Locale) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        FONT_ZH_HANS_NAME.to_owned(),
        Arc::new(FontData::from_static(FONT_ZH_HANS)),
    );
    fonts.font_data.insert(
        FONT_ZH_HANT_NAME.to_owned(),
        Arc::new(FontData::from_static(FONT_ZH_HANT)),
    );

    let order: [&str; 4] = match locale {
        Locale::ZhHantTw => [FONT_ZH_HANT_NAME, FONT_ZH_HANS_NAME, "Ubuntu-Light", "Hack"],
        _ => [FONT_ZH_HANS_NAME, FONT_ZH_HANT_NAME, "Ubuntu-Light", "Hack"],
    };
    // Appended, never inserted at the front: the Latin faces keep their glyphs
    // and metrics, so English text is byte- and pixel-identical to the base.
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        let list = fonts.families.entry(family).or_default();
        list.push(order[0].to_owned());
        list.push(order[1].to_owned());
    }
    fonts
}

/// Install the fonts for `locale` on `ctx`. Cheap to call again on a locale
/// switch; egui rebuilds its glyph atlas and keeps widget state (ids are
/// positional, never text-derived).
pub fn install_fonts(ctx: &egui::Context, locale: Locale) {
    ctx.set_fonts(font_definitions(locale));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_ids_round_trip() {
        for loc in Locale::ALL {
            assert_eq!(
                Locale::from_config(loc.id()),
                loc,
                "{loc:?} id must round-trip"
            );
        }
        assert_eq!(Locale::default(), Locale::English);
        assert_eq!(Locale::from_config(""), Locale::English);
        assert_eq!(Locale::from_config("zh-Hans"), Locale::English);
        assert_eq!(Locale::from_config("zh-Hant-HK"), Locale::English);
        assert_eq!(Locale::from_config("ZH-HANS-CN"), Locale::English);
        assert_eq!(Locale::from_config(" zh-Hans-CN "), Locale::ZhHansCn);
        assert_eq!(Locale::from_config("fr"), Locale::English);
    }

    #[test]
    fn fmt_fills_placeholders_in_order() {
        assert_eq!(fmt(Locale::English, Key::CountOf, &["3", "7"]), "3 of 7");
        assert_eq!(fmt(Locale::ZhHansCn, Key::CountOf, &["3", "7"]), "3 / 7 项");
        assert_eq!(
            fmt(Locale::ZhHantTw, Key::ConnectedTo, &["host-lab"]),
            "已連線：host-lab"
        );
    }

    #[test]
    fn english_error_text_matches_core() {
        use ebbtop_core::client::ProbeFailure as P;
        for kind in [
            P::AuthRefused,
            P::Unreachable,
            P::Timeout,
            P::NotAgent,
            P::Ambiguous,
        ] {
            let (h, n) = failure_keys(kind);
            assert_eq!(
                text(Locale::English, h),
                kind.headline(),
                "{kind:?} headline drift"
            );
            assert_eq!(
                text(Locale::English, n),
                kind.next_action(),
                "{kind:?} next_action drift"
            );
        }
    }
}
