// SPDX-License-Identifier: MIT
//! French, English, Japanese and Simplified Chinese strings. Texts of several lines are separated by `\n`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    Fr,
    En,
    Ja,
    Zh,
}

pub const LANGS: [Lang; 4] = [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh];

impl Lang {
    /// From a locale such as `fr_FR.UTF-8` or `zh_CN`; anything unknown gives French.
    pub fn from_code(code: &str) -> Lang {
        let c = code.to_lowercase();
        if c.starts_with("en") {
            Lang::En
        } else if c.starts_with("ja") {
            Lang::Ja
        } else if c.starts_with("zh") {
            Lang::Zh
        } else {
            Lang::Fr
        }
    }

    pub fn code(self) -> &'static str {
        ["fr", "en", "ja", "zh"][self as usize]
    }

    /// The language written in itself, as the picker lists it.
    pub fn native_name(self) -> &'static str {
        ["Français", "English", "日本語", "中文"][self as usize]
    }

    pub fn next(self) -> Lang {
        LANGS[(self as usize + 1) % LANGS.len()]
    }

    /// Face of the Noto Sans CJK collection (Han glyphs differ: Japanese = 0, Simplified Chinese = 2).
    pub fn cjk_face(self) -> u32 {
        if self == Lang::Zh {
            2
        } else {
            0
        }
    }
}

macro_rules! strings {
    ($($name:ident: $fr:expr, $en:expr, $ja:expr, $zh:expr;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Str { $($name),* }

        pub const ALL: &[Str] = &[$(Str::$name),*];

        pub fn tr(lang: Lang, s: Str) -> &'static str {
            match s { $(Str::$name => [$fr, $en, $ja, $zh][lang as usize]),* }
        }
    };
}

strings! {
    Title: "ZeroLab", "ZeroLab", "ZeroLab", "ZeroLab";
    StateOk: "OK", "OK", "正常", "正常";
    StateWarn: "À vérifier", "Check", "注意", "注意";
    StateDown: "Hors ligne", "Offline", "オフライン", "离线";
    HelpTitle: "Aide", "Help", "ヘルプ", "帮助";
    HelpBody: "←→↑↓ ou F Z X C : déplacer la sélection.\nTab : page suivante - , : page précédente - 1-9 : page N.\nEnter : détail - K : tester la connexion.\nE : écran externe - L : grille/liste.\nT : thème - R : actualiser - H ou ? : aide.\nActions : P/O/A, Shift+E active (tuile, détail).\nEsc : retour ou quitter.",
        "←→↑↓ or F Z X C: move the selection.\nTab: next page - ,: previous page - 1-9: page N.\nEnter: detail - K: test the connection.\nE: external screen - L: grid/list.\nT: theme - R: refresh - H or ?: help.\nActions: P/O/A, Shift+E enables (tile, detail).\nEsc: back or quit.",
        "←→↑↓ または F Z X C ：選択を移動。\nTab：次のページ - ,：前のページ - 1-9：ページ N。\nEnter：詳細 - K：接続テスト。\nE：外部画面 - L：グリッド/リスト。\nT：テーマ - R：更新 - H または ?：ヘルプ。\n操作：P/O/A、Shift+E 有効化（タイル/詳細）。\nEsc：戻る・終了。",
        "←→↑↓ 或 F Z X C ：移动选择。\nTab：下一页 - ,：上一页 - 1-9：第 N 页。\nEnter：详情 - K：测试连接。\nE：外屏 - L：网格/列表。\nT：主题 - R：刷新 - H 或 ?：帮助。\n操作：P/O/A、Shift+E 启用（磁贴/详情）。\nEsc：返回或退出。";
    ModeGrid: "Grille", "Grid", "グリッド", "网格";
    ModeList: "Liste", "List", "リスト", "列表";
    HintMove: "déplacer", "move", "移動", "移动";
    HintMode: "grille/liste", "grid/list", "グリッド/リスト", "网格/列表";
    HintPage: "page suivante", "next page", "次のページ", "下一页";
    HintPages: "page N", "page N", "ページ N", "第 N 页";
    HintView: "détail", "detail", "詳細", "详情";
    HintHelp: "aide", "help", "ヘルプ", "帮助";
    HintTheme: "thème", "theme", "テーマ", "主题";
    HintTest: "test", "test", "テスト", "测试";
    HintExternal: "externe", "external", "外部", "外屏";
    HintLang: "langue", "language", "言語", "语言";
    HintScroll: "défiler", "scroll", "スクロール", "滚动";
    HintBack: "retour", "back", "戻る", "返回";
    HintOk: "valider", "OK", "OK", "确定";
    HintQuit: "quitter", "quit", "終了", "退出";
    StepConfig: "Configuration", "Configuration", "設定", "配置";
    StepDns: "DNS + connexion", "DNS + connect", "DNS + 接続", "DNS + 连接";
    StepResponse: "Réponse", "Response", "応答", "响应";
    Empty: "Aucun service", "No services", "サービスなし", "没有服务";
    HelpKeyOk: "OK", "OK", "正常", "正常";
    AdviceDns: "DNS : nom introuvable, vérifiez l'adresse du serveur",
        "DNS: host not found, check the server address",
        "DNS：ホストが見つかりません。サーバーアドレスを確認してください",
        "DNS：找不到主机，请检查服务器地址";
    AdviceRefused: "Connexion refusée, service arrêté ou mauvais port",
        "Connection refused, service stopped or wrong port",
        "接続拒否：サービス停止中かポートが違います",
        "连接被拒绝：服务已停止或端口错误";
    AdviceTimeout: "Délai dépassé, hôte injoignable ou pare-feu",
        "Timed out, host unreachable or firewall",
        "タイムアウト：ホストに到達できないかファイアウォールです",
        "超时：主机不可达或防火墙拦截";
    AdviceTls: "Certificat TLS refusé, activez le mode auto-signé ou corrigez le certificat",
        "TLS certificate rejected, allow self-signed or fix the certificate",
        "TLS証明書が拒否されました。自己署名を許可するか証明書を修正してください",
        "TLS 证书被拒绝：请允许自签名或修复证书";
    AdviceAuth: "Authentification refusée, vérifiez l'utilisateur et le mot de passe ou jeton",
        "Authentication failed, check the user and password or token",
        "認証に失敗しました。ユーザーとパスワードまたはトークンを確認してください",
        "身份验证失败：请检查用户名和密码或令牌";
    AdviceNotFound: "URL introuvable (404), vérifiez le chemin de l'API",
        "Not found (404), check the API path",
        "見つかりません (404)。APIのパスを確認してください",
        "未找到 (404)：请检查 API 路径";
    AdviceOther: "Erreur :", "Error:", "エラー：", "错误：";
    HintEdit: "modifier", "edit", "編集", "编辑";
    HintDelete: "supprimer", "delete", "削除", "删除";
    HintField: "champ", "field", "項目", "字段";
    HintConnect: "connecter", "connect", "接続", "连接";
    HintCancel: "annuler", "cancel", "キャンセル", "取消";
    HintValidate: "valider", "confirm", "確定", "确认";
    SvcTitle: "Services", "Services", "サービス", "服务";
    SvcAdd: "+ Ajouter", "+ Add", "+ 追加", "+ 添加";
    SvcNew: "Nouveau service", "New service", "新しいサービス", "新建服务";
    SvcEdit: "Modifier le service", "Edit service", "サービスを編集", "编辑服务";
    SvcEmptyList: "Aucun service ajouté", "No services added", "追加されたサービスはありません", "尚未添加服务";
    SvcFieldKind: "Service", "Service", "サービス", "类型";
    SvcFieldName: "Nom", "Name", "名前", "名称";
    SvcFieldAddress: "Adresse", "Address", "アドレス", "地址";
    SvcFieldUser: "Utilisateur", "User", "ユーザー", "用户";
    SvcFieldSecret: "Mot de passe", "Password", "パスワード", "密码";
    SvcFieldMode: "Connexion par", "Sign in with", "認証方法", "登录方式";
    SvcFieldCert: "Certificat", "Certificate", "証明書", "证书";
    SvcModePassword: "mot de passe", "password", "パスワード", "密码";
    SvcModeToken: "jeton", "token", "トークン", "令牌";
    SvcCertSelf: "accepter l'auto-signé", "accept self-signed", "自己署名を許可", "接受自签名";
    SvcCertValid: "doit être valide", "must be valid", "有効な証明書のみ", "必须有效";
    SvcConnect: "Connecter", "Connect", "接続", "连接";
    SvcConnecting: "Connexion…", "Connecting…", "接続中…", "正在连接…";
    SvcOtpTitle: "Code à deux facteurs", "Two-factor code", "二要素認証", "两步验证";
    SvcOtpLabel: "Code de l'application d'authentification", "Authenticator code", "認証アプリのコード", "验证器应用中的代码";
    SvcDone: "Service enregistré", "Service saved", "サービスを保存しました", "服务已保存";
    SvcFailed: "Échec de la connexion", "Connection failed", "接続に失敗しました", "连接失败";
    SvcErrName: "Nom requis", "Name required", "名前を入力してください", "请输入名称";
    SvcErrAddress: "Adresse requise", "Address required", "アドレスを入力してください", "请输入地址";
    SvcErrUser: "Utilisateur requis", "User required", "ユーザーを入力してください", "请输入用户名";
    SvcErrSecret: "Mot de passe ou jeton requis", "Password or token required", "パスワードまたはトークンを入力してください", "请输入密码或令牌";
    SvcHintDeleteConfirm: "confirmer la suppression", "confirm delete", "削除を確定", "确认删除";
    ConfirmTitle: "Écran externe", "External screen", "外部画面", "外部屏幕";
    ConfirmQuestion: "Le panneau externe affiche-t-il l'image ?",
        "Does the external panel show the picture?",
        "外部パネルに画像が表示されていますか？",
        "外部面板是否显示图像？";
    ConfirmYes: "oui", "yes", "はい", "是";
    ConfirmNo: "non", "no", "いいえ", "否";
    NoticeExtUnavailable: "écran externe indisponible", "external screen unavailable", "外部画面が使用できません", "外部屏幕不可用";
    CompanionUpdate: "maj", "upd", "更新", "更新";
    CompanionService: "service", "service", "サービス", "服务";
    PickerTitle: "Entités", "Entities", "エンティティ", "实体";
    PickerSelected: "sélectionnées", "selected", "件選択", "项已选";
    PickerFilter: "filtre", "filter", "フィルター", "筛选";
    PickerCheck: "cocher", "check", "チェック", "勾选";
    PickerEmpty: "Aucune entité", "No entities", "エンティティなし", "没有实体";
    PickerLoading: "Chargement des entités…", "Loading entities…", "エンティティを読み込み中…", "正在加载实体…";
    PickerFailed: "Échec du chargement", "Loading failed", "読み込みに失敗しました", "加载失败";
    PickerConfigOnly: "modifie entities dans config.json",
        "edit entities in config.json",
        "config.json の entities を編集してください",
        "请在 config.json 中修改 entities";
    ActionPause5: "pause 5 min", "pause 5 min", "5分停止", "暂停 5 分钟";
    ActionPause60: "pause 1 h", "pause 1 h", "1時間停止", "暂停 1 小时";
    ActionEnableBlocking: "activer le blocage", "enable blocking", "ブロックを有効化", "启用拦截";
    ActionEnableProtection: "activer la protection", "enable protection", "保護を有効化", "启用保护";
    ActionToggleAltSpeed: "basculer vitesse alt.", "toggle alt speeds", "代替速度を切替", "切换备用速度";
    ActionGeneric: "action", "action", "操作", "操作";
    ActionConfirm: "appuie encore sur {key} pour : {label}",
        "press {key} again for: {label}",
        "もう一度 {key} を押して {label}",
        "再按 {key} 执行：{label}";
    ActionOk: "OK : {msg}", "OK: {msg}", "OK：{msg}", "OK：{msg}";
    ActionErr: "échec : {msg}", "failed: {msg}", "失敗：{msg}", "失败：{msg}";
}

/// The connection test's steps come from the core with three fixed labels (`config`, `dns+connect`, `réponse`);
/// the screen shows them in the user's language. Any other label is kept as is.
pub fn step_label(lang: Lang, label: &str) -> &str {
    match label.trim() {
        "config" => tr(lang, Str::StepConfig),
        "dns+connect" => tr(lang, Str::StepDns),
        "réponse" | "reponse" => tr(lang, Str::StepResponse),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_exists_in_every_language_with_the_same_number_of_lines() {
        for &s in ALL {
            for lang in LANGS {
                assert!(!tr(lang, s).is_empty(), "{lang:?} {s:?}");
                assert_eq!(tr(lang, s).lines().count(), tr(Lang::Fr, s).lines().count(), "{lang:?} {s:?}");
            }
        }
    }

    #[test]
    fn the_language_follows_the_locale() {
        assert_eq!(Lang::from_code("ja_JP.UTF-8"), Lang::Ja);
        assert_eq!(Lang::from_code("zh_CN"), Lang::Zh);
        assert_eq!(Lang::from_code("en_US.UTF-8"), Lang::En);
        assert_eq!(Lang::from_code("C"), Lang::Fr);
        assert_eq!(Lang::Zh.next(), Lang::Fr);
        assert_eq!(Lang::default(), Lang::Fr);
    }

    #[test]
    fn chinese_uses_the_second_face() {
        assert_eq!(Lang::Ja.cjk_face(), 0);
        assert_eq!(Lang::Zh.cjk_face(), 2);
        assert_eq!(Lang::Fr.cjk_face(), 0);
    }

    #[test]
    fn key_hints_match_the_actions() {
        for lang in LANGS {
            assert_eq!(tr(lang, Str::HintMode), ["grille/liste", "grid/list", "グリッド/リスト", "网格/列表"][lang as usize]);
            assert_eq!(tr(lang, Str::HintPage), ["page suivante", "next page", "次のページ", "下一页"][lang as usize]);
            assert_eq!(tr(lang, Str::HintPages), ["page N", "page N", "ページ N", "第 N 页"][lang as usize]);
            assert_eq!(tr(lang, Str::HintTheme), ["thème", "theme", "テーマ", "主题"][lang as usize]);
            let help = tr(lang, Str::HelpBody);
            for key in ["←→↑↓", "F Z X C", "Enter", "K", "E", "L", "T", "H", "?", "Esc", "Tab", "1-9", ","] {
                assert!(help.contains(key), "{lang:?}: {key:?} missing from {help}");
            }
            assert!(!help.contains("langue") && !help.contains("language"), "{lang:?}: {help}");
        }
    }

    #[test]
    fn core_step_labels_are_translated_in_every_language() {
        let expected_fr = ["Configuration", "DNS + connexion", "Réponse"];
        let expected_en = ["Configuration", "DNS + connect", "Response"];
        let expected_ja = ["設定", "DNS + 接続", "応答"];
        let expected_zh = ["配置", "DNS + 连接", "响应"];
        for (lang, expected) in [(Lang::Fr, expected_fr), (Lang::En, expected_en), (Lang::Ja, expected_ja), (Lang::Zh, expected_zh)] {
            for (label, want) in ["config", "dns+connect", "réponse"].into_iter().zip(expected) {
                assert_eq!(step_label(lang, label), want, "{lang:?} {label:?}");
            }
            // an unknown label is shown unchanged (trimmed), never dropped or emptied
            assert_eq!(step_label(lang, "  custom step "), "custom step");
            assert_eq!(step_label(lang, ""), "");
        }
        // the three labels come out different from the raw core keys in the non-French languages
        for (i, label) in ["config", "dns+connect", "réponse"].into_iter().enumerate() {
            assert_ne!(step_label(Lang::En, label), ["config", "dns+connect", "réponse"][i]);
            assert_ne!(step_label(Lang::Ja, label), step_label(Lang::Zh, label), "ja and zh differ on {label}");
        }
    }
}
