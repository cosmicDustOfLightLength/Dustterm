//! The list of icons in the host editor, searched by name and by what they are used for.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, SharedString, Window,
    assets::IconName,
    component::{
        Icon,
        searchable_list::{SearchableListItem, SearchableVec},
        select::{SelectEvent, SelectState},
    },
    div,
    prelude::*,
    px,
};

pub(crate) type HostIconSelect = SelectState<SearchableVec<HostIconOption>>;
pub(crate) type HostIconSelectEvent = SelectEvent<SearchableVec<HostIconOption>>;

/// Words that find an icon although its name says something else, in English and Polish. These
/// icons come first in the list, because hosts need them most.
const USES: &[(&str, &str)] = &[
    ("server", "ssh serwer linux host vps"),
    ("terminal", "ssh telnet konsola console shell bash"),
    ("square-terminal", "ssh konsola console shell bash cmd powershell"),
    ("server-cog", "serwer konfiguracja admin"),
    ("hard-drive", "dysk nas storage backup kopia"),
    ("database", "baza danych sql mysql postgres"),
    ("router", "openwrt mikrotik wifi brama gateway"),
    ("ethernet-port", "switch lan sieć przełącznik"),
    ("network", "sieć lan switch topologia"),
    ("wifi", "sieć bezprzewodowa access point ap"),
    ("antenna", "radio lte 5g bts gsm antena"),
    ("radio-tower", "bts lte 5g gsm enb gnb nadajnik antena"),
    ("satellite-dish", "antena sat sdr"),
    ("signal", "zasięg lte 5g gsm modem"),
    ("cable", "serial com port szeregowy uart rs232 kabel"),
    ("usb", "serial com port szeregowy uart ftdi"),
    ("microchip", "esp32 arduino stm32 mikrokontroler chip iot"),
    ("cpu", "esp32 procesor raspberry płytka"),
    ("circuit-board", "płytka elektronika raspberry arduino iot"),
    ("bluetooth", "ble"),
    ("nfc", "karta sim rfid"),
    ("container", "docker podman kontener"),
    ("box", "docker lxc vm maszyna wirtualna kontener"),
    ("boxes", "docker compose kubernetes klaster cluster proxmox"),
    ("cloud", "chmura vps aws azure"),
    ("globe", "www http strona internet web"),
    ("webhook", "api mqtt"),
    ("mail", "poczta smtp"),
    ("shield", "firewall zapora vpn bezpieczeństwo"),
    ("lock", "vpn hasło bezpieczeństwo"),
    ("key", "klucz ssh"),
    ("house", "dom home assistant"),
    ("building", "firma biuro praca"),
    ("factory", "praca przemysł plc"),
    ("lightbulb", "światło lampa led smart"),
    ("plug", "zasilanie gniazdko"),
    ("zap", "prąd energia zasilanie"),
    ("battery", "bateria ups"),
    ("thermometer", "temperatura czujnik sensor"),
    ("camera", "kamera"),
    ("cctv", "kamera monitoring"),
    ("printer", "drukarka 3d"),
    ("phone", "telefon voip sip"),
    ("smartphone", "telefon android gsm"),
    ("tablet", "android"),
    ("tv", "telewizor telewizja"),
    ("laptop", "komputer notebook"),
    ("monitor", "komputer ekran pc"),
    ("pc-case", "komputer stacjonarny pc"),
    ("memory-stick", "ram pamięć"),
    ("folder-open", "sftp ftp pliki folder"),
    ("git-branch", "git gitea repozytorium"),
    ("code", "programowanie dev"),
    ("bug", "test debug błąd"),
    ("flask-conical", "test lab laboratorium"),
    ("activity", "monitoring grafana wykres"),
    ("gauge", "monitoring licznik"),
    ("car", "samochód auto"),
    ("gamepad-2", "gra konsola serwer gier"),
    ("music", "muzyka audio"),
    ("star", "ważne ulubione gwiazda"),
];

static BY_NAME: LazyLock<HashMap<&'static str, IconName>> = LazyLock::new(|| {
    IconName::ALL
        .iter()
        .map(|icon| (&*Box::leak(name_of(*icon).into_boxed_str()), *icon))
        .collect()
});

/// Finds "światło" also when somebody types "swiatlo".
fn without_accents(text: &str) -> String {
    text.chars()
        .map(|sign| match sign {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            other => other,
        })
        .collect()
}

fn name_of(icon: IconName) -> String {
    let path = icon.path();
    let name = path.strip_prefix("icons/").unwrap_or(&path);
    name.strip_suffix(".svg").unwrap_or(name).to_owned()
}

/// The icon saved with a host; `None` for no choice and for a name that no longer exists.
pub(crate) fn chosen_icon(name: Option<&str>) -> Option<IconName> {
    BY_NAME.get(name?).copied()
}

/// The name chosen by the user for a group of the program, or the usual one.
pub(super) fn program_group_name(chosen: &str, usual: &'static str) -> SharedString {
    match chosen.trim() {
        "" => crate::locale::text(usual),
        name => name.to_owned().into(),
    }
}

#[derive(Clone)]
pub(crate) struct HostIconOption {
    name: Option<String>,
    icon: Option<IconName>,
    title: SharedString,
    /// Everything that the search looks at, in lowercase and without accents.
    words: SharedString,
}

impl HostIconOption {
    fn new(name: &str, icon: IconName, uses: &str) -> Self {
        let title = name.replace('-', " ");
        Self {
            words: without_accents(&format!("{title} {name} {uses}")).into(),
            name: Some(name.to_owned()),
            icon: Some(icon),
            title: title.into(),
        }
    }

    fn row(&self) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w(px(0.))
            .children(self.icon.map(|icon| Icon::new(icon).size(px(16.)).flex_none()))
            .child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.title.clone()),
            )
            .into_any_element()
    }
}

impl SearchableListItem for HostIconOption {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(self.row())
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.row()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }

    /// Every typed word has to be a part of the name or of the uses.
    fn matches(&self, query: &str) -> bool {
        let query = without_accents(&query.to_lowercase());
        query.split_whitespace().all(|word| self.words.contains(word))
    }
}

fn icon_options(default: SharedString) -> Vec<HostIconOption> {
    let mut options = vec![HostIconOption {
        name: None,
        icon: None,
        // A search is for an icon; without one the default is on top.
        words: SharedString::default(),
        title: default,
    }];
    let mut listed = HashSet::new();
    for (name, uses) in USES {
        if let Some(icon) = chosen_icon(Some(name)) {
            listed.insert(*name);
            options.push(HostIconOption::new(name, icon, uses));
        }
    }
    let mut others: Vec<_> = BY_NAME
        .iter()
        .filter(|(name, _)| !listed.contains(*name))
        .collect();
    others.sort_unstable_by_key(|(name, _)| **name);
    options.extend(
        others
            .into_iter()
            .map(|(name, icon)| HostIconOption::new(name, *icon, "")),
    );
    options
}

pub(crate) fn icon_select<T: 'static>(
    selected: Option<&String>,
    default: SharedString,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<HostIconSelect> {
    let select = cx.new(|cx| {
        SelectState::new(SearchableVec::new(icon_options(default)), None, window, cx).searchable(true)
    });
    select.update(cx, |select, cx| {
        select.set_selected_value(&selected.cloned(), window, cx);
    });
    select
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(query: &str) -> Vec<String> {
        icon_options("default".into())
            .into_iter()
            .filter(|option| option.matches(query))
            .filter_map(|option| option.name)
            .collect()
    }

    #[test]
    fn icons_are_found_by_name_and_by_use() {
        assert_eq!(found("").len(), BY_NAME.len());
        assert!(BY_NAME.len() > 1_500);
        assert_eq!(&found("ssh")[..3], ["server", "terminal", "square-terminal"]);
        let tele = found("tele");
        for name in ["smartphone", "phone", "tv", "telescope"] {
            assert!(tele.iter().any(|found| found == name), "{name}");
        }
        assert_eq!(found("ESP32"), ["microchip", "cpu"]);
        assert_eq!(found("radio tower"), ["radio-tower"]);
        assert_eq!(found("Światło"), found("swiatlo"));
        assert_eq!(found("swiatlo"), ["lightbulb"]);
        // The first row, the default icon, is there only without a search.
        let default = &icon_options("default".into())[0];
        assert!(default.matches("") && !default.matches("d"));
        assert!(found("no such icon").is_empty());
    }

    #[test]
    fn every_listed_use_has_an_icon_and_unknown_names_fall_back() {
        for (name, _) in USES {
            assert!(chosen_icon(Some(name)).is_some(), "{name}");
        }
        assert_eq!(chosen_icon(Some("router")), Some(IconName::Router));
        assert_eq!(chosen_icon(Some("does-not-exist")), None);
        assert_eq!(chosen_icon(None), None);
    }
}
