use crate::engine;
use gtk::{
    gio,
    glib::{self, variant::ToVariant},
    prelude::*,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::atomic::{AtomicU32, Ordering},
};

const WATCHER_BUS: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const MENU_IFACE: &str = "com.canonical.dbusmenu";
const ICON_NAME: &str = "audio-input-microphone-symbolic";
const APP_TITLE: &str = "Just Whisper";

const MENU_ROOT_ID: i32 = 0;
const MENU_STATUS_ID: i32 = 1;
const MENU_SEP_TOP_ID: i32 = 2;
const MENU_TOGGLE_ID: i32 = 3;
const MENU_SEP_BOTTOM_ID: i32 = 4;
const MENU_QUIT_ID: i32 = 5;

static INSTANCE_COUNTER: AtomicU32 = AtomicU32::new(1);

const ITEM_XML: &str = r#"
<node>
  <interface name="org.kde.StatusNotifierItem">
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="i" access="read"/>
    <property name="IconThemePath" type="s" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="OverlayIconName" type="s" access="read"/>
    <property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionIconName" type="s" access="read"/>
    <property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionMovieName" type="s" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <method name="ContextMenu">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="Activate">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="ProvideXdgActivationToken">
      <arg name="token" type="s" direction="in"/>
    </method>
    <method name="SecondaryActivate">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="XAyatanaSecondaryActivate">
      <arg name="timestamp" type="u" direction="in"/>
    </method>
    <method name="Scroll">
      <arg name="delta" type="i" direction="in"/>
      <arg name="orientation" type="s" direction="in"/>
    </method>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewAttentionIcon"/>
    <signal name="NewOverlayIcon"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus">
      <arg name="status" type="s"/>
    </signal>
  </interface>
</node>
"#;

const MENU_XML: &str = r#"
<node>
  <interface name="com.canonical.dbusmenu">
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconThemePath" type="as" access="read"/>
    <method name="GetLayout">
      <arg type="i" name="parentId" direction="in"/>
      <arg type="i" name="recursionDepth" direction="in"/>
      <arg type="as" name="propertyNames" direction="in"/>
      <arg type="u" name="revision" direction="out"/>
      <arg type="(ia{sv}av)" name="layout" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg type="ai" name="ids" direction="in"/>
      <arg type="as" name="propertyNames" direction="in"/>
      <arg type="a(ia{sv})" name="properties" direction="out"/>
    </method>
    <method name="GetProperty">
      <arg type="i" name="id" direction="in"/>
      <arg type="s" name="name" direction="in"/>
      <arg type="v" name="value" direction="out"/>
    </method>
    <method name="Event">
      <arg type="i" name="id" direction="in"/>
      <arg type="s" name="eventId" direction="in"/>
      <arg type="v" name="data" direction="in"/>
      <arg type="u" name="timestamp" direction="in"/>
    </method>
    <method name="EventGroup">
      <arg type="a(isvu)" name="events" direction="in"/>
      <arg type="ai" name="idErrors" direction="out"/>
    </method>
    <method name="AboutToShow">
      <arg type="i" name="id" direction="in"/>
      <arg type="b" name="needUpdate" direction="out"/>
    </method>
    <method name="AboutToShowGroup">
      <arg type="ai" name="ids" direction="in"/>
      <arg type="ai" name="updatesNeeded" direction="out"/>
      <arg type="ai" name="idErrors" direction="out"/>
    </method>
    <signal name="ItemsPropertiesUpdated">
      <arg type="a(ia{sv})" name="updatedProps"/>
      <arg type="a(ias)" name="removedProps"/>
    </signal>
    <signal name="LayoutUpdated">
      <arg type="u" name="revision"/>
      <arg type="i" name="parent"/>
    </signal>
    <signal name="ItemActivationRequested">
      <arg type="i" name="id"/>
      <arg type="u" name="timestamp"/>
    </signal>
  </interface>
</node>
"#;

#[derive(Clone)]
struct TrayState {
    phase: u8,
    window_visible: bool,
    revision: u32,
    menu_dirty: bool,
    activation_token: Option<String>,
    name_acquired: bool,
    watcher_present: bool,
}

impl TrayState {
    fn new(window_visible: bool) -> Self {
        Self {
            phase: engine::IDLE,
            window_visible,
            revision: 1,
            menu_dirty: false,
            activation_token: None,
            name_acquired: false,
            watcher_present: false,
        }
    }

    fn phase_text(&self) -> &'static str {
        match self.phase {
            engine::RECORDING => "Kaydediliyor…",
            engine::PROCESSING => "İşleniyor…",
            _ => "Hazır",
        }
    }

    fn status_menu_label(&self) -> String {
        format!("{APP_TITLE} · {}", self.phase_text())
    }

    fn toggle_menu_label(&self) -> &'static str {
        if self.window_visible {
            "Ayarları gizle"
        } else {
            "Ayarları aç"
        }
    }
}

struct Registration {
    bus: gio::DBusConnection,
    item_id: Option<gio::RegistrationId>,
    menu_id: Option<gio::RegistrationId>,
    owner_id: Option<gio::OwnerId>,
    watcher_id: Option<gio::WatcherId>,
}

impl Registration {
    fn unregister(&mut self) {
        if let Some(id) = self.watcher_id.take() {
            gio::bus_unwatch_name(id);
        }
        if let Some(id) = self.owner_id.take() {
            gio::bus_unown_name(id);
        }
        if let Some(id) = self.menu_id.take() {
            let _ = self.bus.unregister_object(id);
        }
        if let Some(id) = self.item_id.take() {
            let _ = self.bus.unregister_object(id);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.unregister();
    }
}

#[derive(Clone)]
pub struct TrayIcon {
    state: Rc<RefCell<TrayState>>,
    registration: Rc<RefCell<Option<Registration>>>,
}

fn empty_pixmaps() -> glib::Variant {
    let element_type = glib::VariantTy::new("(iiay)").unwrap();
    glib::Variant::array_from_iter_with_type(element_type, std::iter::empty::<glib::Variant>())
}

fn tooltip_variant(state: &TrayState) -> glib::Variant {
    glib::Variant::tuple_from_iter([
        ICON_NAME.to_variant(),
        empty_pixmaps(),
        APP_TITLE.to_variant(),
        state.phase_text().to_variant(),
    ])
}

fn item_property(state: &TrayState, name: &str) -> glib::Variant {
    match name {
        "Category" => "ApplicationStatus".to_variant(),
        "Id" => "just-whisper".to_variant(),
        "Title" => APP_TITLE.to_variant(),
        "Status" => "Active".to_variant(),
        "WindowId" => 0i32.to_variant(),
        "IconThemePath" => "".to_variant(),
        "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH)
            .expect("valid D-Bus object path")
            .to_variant(),
        "ItemIsMenu" => false.to_variant(),
        "IconName" => ICON_NAME.to_variant(),
        "IconPixmap" | "OverlayIconPixmap" | "AttentionIconPixmap" => empty_pixmaps(),
        "OverlayIconName" | "AttentionIconName" | "AttentionMovieName" => "".to_variant(),
        "ToolTip" => tooltip_variant(state),
        _ => "".to_variant(),
    }
}

fn insert_if_requested(
    dict: &glib::VariantDict,
    requested: &[String],
    key: &str,
    value: impl ToVariant,
) {
    if requested.is_empty() || requested.iter().any(|name| name == key) {
        dict.insert(key, value.to_variant());
    }
}

fn menu_item_props(state: &TrayState, id: i32, requested: &[String]) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    match id {
        MENU_ROOT_ID => {
            insert_if_requested(&dict, requested, "children-display", "submenu");
        }
        MENU_STATUS_ID => {
            insert_if_requested(&dict, requested, "label", state.status_menu_label());
            insert_if_requested(&dict, requested, "enabled", false);
            insert_if_requested(&dict, requested, "visible", true);
        }
        MENU_SEP_TOP_ID | MENU_SEP_BOTTOM_ID => {
            insert_if_requested(&dict, requested, "type", "separator");
            insert_if_requested(&dict, requested, "visible", true);
        }
        MENU_TOGGLE_ID => {
            insert_if_requested(&dict, requested, "label", state.toggle_menu_label());
            insert_if_requested(&dict, requested, "enabled", true);
            insert_if_requested(&dict, requested, "visible", true);
        }
        MENU_QUIT_ID => {
            insert_if_requested(&dict, requested, "label", "Çıkış");
            insert_if_requested(&dict, requested, "enabled", true);
            insert_if_requested(&dict, requested, "visible", true);
        }
        _ => {}
    }
    dict.end()
}

fn menu_layout_node(state: &TrayState, id: i32, depth: i32, requested: &[String]) -> glib::Variant {
    let props = menu_item_props(state, id, requested);
    let child_ids: &[i32] = if id == MENU_ROOT_ID && depth != 0 {
        &[
            MENU_STATUS_ID,
            MENU_SEP_TOP_ID,
            MENU_TOGGLE_ID,
            MENU_SEP_BOTTOM_ID,
            MENU_QUIT_ID,
        ]
    } else {
        &[]
    };
    let next_depth = if depth < 0 { -1 } else { depth - 1 };
    let children = glib::Variant::array_from_iter_with_type(
        glib::VariantTy::VARIANT,
        child_ids.iter().map(|&child| {
            glib::Variant::from_variant(&menu_layout_node(state, child, next_depth, requested))
        }),
    );
    glib::Variant::tuple_from_iter([id.to_variant(), props, children])
}

fn menu_group_properties(state: &TrayState, ids: &[i32], requested: &[String]) -> glib::Variant {
    let default_ids = [
        MENU_ROOT_ID,
        MENU_STATUS_ID,
        MENU_SEP_TOP_ID,
        MENU_TOGGLE_ID,
        MENU_SEP_BOTTOM_ID,
        MENU_QUIT_ID,
    ];
    let target = if ids.is_empty() {
        &default_ids[..]
    } else {
        ids
    };
    let entry_type = glib::VariantTy::new("(ia{sv})").unwrap();
    let entries = glib::Variant::array_from_iter_with_type(
        entry_type,
        target.iter().map(|&id| {
            glib::Variant::tuple_from_iter([id.to_variant(), menu_item_props(state, id, requested)])
        }),
    );
    glib::Variant::tuple_from_iter([entries])
}

fn menu_single_property(state: &TrayState, id: i32, name: &str) -> glib::Variant {
    let dict = menu_item_props(state, id, &[name.to_owned()]);
    let value = glib::VariantDict::new(Some(&dict))
        .lookup_value(name, None)
        .unwrap_or_else(|| "".to_variant());
    glib::Variant::tuple_from_iter([glib::Variant::from_variant(&value)])
}

fn register_with_watcher(bus: &gio::DBusConnection, service_name: &str) {
    let service = service_name.to_owned();
    bus.call(
        Some(WATCHER_BUS),
        WATCHER_PATH,
        WATCHER_IFACE,
        "RegisterStatusNotifierItem",
        Some(&(service_name,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5_000,
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok(_) => trace!("tray.registered service={service}"),
            Err(error) => trace!("tray.register_failed service={service} error={error}"),
        },
    );
}

fn present_window(window: &gtk::ApplicationWindow, state: &Rc<RefCell<TrayState>>) {
    let token = state.borrow_mut().activation_token.take();
    if let Some(token) = token.filter(|value| !value.is_empty()) {
        window.set_startup_id(&token);
    }
    window.present();
}

fn toggle_window(window: &gtk::ApplicationWindow, state: &Rc<RefCell<TrayState>>) {
    if window.is_visible() {
        window.set_visible(false);
    } else {
        present_window(window, state);
    }
}

impl TrayIcon {
    pub fn new(
        app: &gtk::Application,
        window: &gtk::ApplicationWindow,
        window_visible: bool,
    ) -> Self {
        let state = Rc::new(RefCell::new(TrayState::new(window_visible)));
        let Some(bus) = app.dbus_connection() else {
            trace!("tray.no_bus");
            return Self {
                state,
                registration: Rc::new(RefCell::new(None)),
            };
        };

        let on_activate = {
            let window = window.clone();
            let state = state.clone();
            Rc::new(move || present_window(&window, &state))
        };
        let on_toggle = {
            let window = window.clone();
            let state = state.clone();
            Rc::new(move || toggle_window(&window, &state))
        };
        let on_quit = {
            let app = app.clone();
            Rc::new(move || app.quit())
        };

        Self::start_on_bus(bus, state, on_activate, on_toggle, on_quit)
    }

    fn start_on_bus(
        bus: gio::DBusConnection,
        state: Rc<RefCell<TrayState>>,
        on_activate: Rc<dyn Fn()>,
        on_toggle: Rc<dyn Fn()>,
        on_quit: Rc<dyn Fn()>,
    ) -> Self {
        let item_node = gio::DBusNodeInfo::for_xml(ITEM_XML).expect("valid StatusNotifierItem XML");
        let item_iface = item_node
            .lookup_interface(ITEM_IFACE)
            .expect("StatusNotifierItem interface");
        let menu_node = gio::DBusNodeInfo::for_xml(MENU_XML).expect("valid DBusMenu XML");
        let menu_iface = menu_node
            .lookup_interface(MENU_IFACE)
            .expect("DBusMenu interface");

        let item_state_prop = state.clone();
        let item_state_call = state.clone();
        let item_activate = on_activate.clone();
        let item_toggle = on_toggle.clone();
        let item_id = bus
            .register_object(ITEM_PATH, &item_iface)
            .property(move |_, _, _, _, name| item_property(&item_state_prop.borrow(), name))
            .method_call(move |_, _, _, _, method, params, invocation| {
                match method {
                    "ProvideXdgActivationToken" => {
                        if let Some((token,)) = params.get::<(String,)>() {
                            item_state_call.borrow_mut().activation_token = Some(token);
                        }
                    }
                    "Activate" => {
                        trace!("tray.activate");
                        item_activate();
                    }
                    "SecondaryActivate" | "XAyatanaSecondaryActivate" => {
                        trace!("tray.secondary_activate");
                        item_toggle();
                    }
                    "ContextMenu" | "Scroll" => {}
                    _ => {
                        invocation.return_error(
                            gio::DBusError::UnknownMethod,
                            &format!("Unknown method {method}"),
                        );
                        return;
                    }
                }
                invocation.return_value(None);
            })
            .build();

        let item_id = match item_id {
            Ok(id) => id,
            Err(error) => {
                trace!("tray.item_register_failed error={error}");
                return Self {
                    state,
                    registration: Rc::new(RefCell::new(None)),
                };
            }
        };

        let menu_state_call = state.clone();
        let menu_toggle = on_toggle;
        let menu_quit = on_quit;
        let menu_id = bus
            .register_object(MENU_PATH, &menu_iface)
            .property(|_, _, _, _, name| match name {
                "Version" => 3u32.to_variant(),
                "TextDirection" => "ltr".to_variant(),
                "Status" => "normal".to_variant(),
                "IconThemePath" => Vec::<String>::new().to_variant(),
                _ => "".to_variant(),
            })
            .method_call(move |_, _, _, _, method, params, invocation| match method {
                "GetLayout" => {
                    let Some((parent_id, depth, props)) = params.get::<(i32, i32, Vec<String>)>()
                    else {
                        invocation.return_error(
                            gio::DBusError::InvalidArgs,
                            "Invalid GetLayout arguments",
                        );
                        return;
                    };
                    let mut st = menu_state_call.borrow_mut();
                    st.menu_dirty = false;
                    let revision = st.revision;
                    let layout = menu_layout_node(&st, parent_id, depth, &props);
                    let reply = glib::Variant::tuple_from_iter([revision.to_variant(), layout]);
                    invocation.return_value(Some(&reply));
                }
                "GetGroupProperties" => {
                    let Some((ids, props)) = params.get::<(Vec<i32>, Vec<String>)>() else {
                        invocation.return_error(
                            gio::DBusError::InvalidArgs,
                            "Invalid GetGroupProperties arguments",
                        );
                        return;
                    };
                    let st = menu_state_call.borrow();
                    let reply = menu_group_properties(&st, &ids, &props);
                    invocation.return_value(Some(&reply));
                }
                "GetProperty" => {
                    let Some((id, name)) = params.get::<(i32, String)>() else {
                        invocation.return_error(
                            gio::DBusError::InvalidArgs,
                            "Invalid GetProperty arguments",
                        );
                        return;
                    };
                    let st = menu_state_call.borrow();
                    let reply = menu_single_property(&st, id, &name);
                    invocation.return_value(Some(&reply));
                }
                "Event" => {
                    if let Some((id, event_id, _data, _timestamp)) =
                        params.get::<(i32, String, glib::Variant, u32)>()
                    {
                        dispatch_menu_event(id, &event_id, &menu_toggle, &menu_quit);
                    }
                    invocation.return_value(None);
                }
                "EventGroup" => {
                    if let Some((events,)) =
                        params.get::<(Vec<(i32, String, glib::Variant, u32)>,)>()
                    {
                        for (id, event_id, _, _) in events {
                            dispatch_menu_event(id, &event_id, &menu_toggle, &menu_quit);
                        }
                    }
                    let reply = (Vec::<i32>::new(),).to_variant();
                    invocation.return_value(Some(&reply));
                }
                "AboutToShow" => {
                    let mut st = menu_state_call.borrow_mut();
                    let need_update = st.menu_dirty;
                    st.menu_dirty = false;
                    invocation.return_value(Some(&(need_update,).to_variant()));
                }
                "AboutToShowGroup" => {
                    let ids = params
                        .get::<(Vec<i32>,)>()
                        .map(|(ids,)| ids)
                        .unwrap_or_default();
                    let mut st = menu_state_call.borrow_mut();
                    let updates = if st.menu_dirty && ids.contains(&MENU_ROOT_ID) {
                        vec![MENU_ROOT_ID]
                    } else {
                        Vec::new()
                    };
                    st.menu_dirty = false;
                    invocation.return_value(Some(&(updates, Vec::<i32>::new()).to_variant()));
                }
                _ => {
                    invocation.return_error(
                        gio::DBusError::UnknownMethod,
                        &format!("Unknown method {method}"),
                    );
                }
            })
            .build();

        let menu_id = match menu_id {
            Ok(id) => id,
            Err(error) => {
                trace!("tray.menu_register_failed error={error}");
                let _ = bus.unregister_object(item_id);
                return Self {
                    state,
                    registration: Rc::new(RefCell::new(None)),
                };
            }
        };

        let instance = INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let service_name = format!(
            "org.kde.StatusNotifierItem-{}-{}",
            std::process::id(),
            instance
        );

        let acquired_state = state.clone();
        let acquired_service = service_name.clone();
        let lost_state = state.clone();
        let owner_id = gio::bus_own_name_on_connection(
            &bus,
            &service_name,
            gio::BusNameOwnerFlags::NONE,
            move |conn, _| {
                let should_register = {
                    let mut st = acquired_state.borrow_mut();
                    st.name_acquired = true;
                    st.watcher_present
                };
                if should_register {
                    register_with_watcher(&conn, &acquired_service);
                }
            },
            move |_, _| {
                lost_state.borrow_mut().name_acquired = false;
            },
        );

        let watch_state = state.clone();
        let watch_service = service_name;
        let vanish_state = state.clone();
        let watcher_id = gio::bus_watch_name_on_connection(
            &bus,
            WATCHER_BUS,
            gio::BusNameWatcherFlags::NONE,
            move |conn, _, _| {
                let should_register = {
                    let mut st = watch_state.borrow_mut();
                    st.watcher_present = true;
                    st.name_acquired
                };
                if should_register {
                    register_with_watcher(&conn, &watch_service);
                }
            },
            move |_, _| {
                vanish_state.borrow_mut().watcher_present = false;
            },
        );

        Self {
            state,
            registration: Rc::new(RefCell::new(Some(Registration {
                bus,
                item_id: Some(item_id),
                menu_id: Some(menu_id),
                owner_id: Some(owner_id),
                watcher_id: Some(watcher_id),
            }))),
        }
    }

    pub fn set_phase(&self, phase: u8) {
        let revision = {
            let mut st = self.state.borrow_mut();
            if st.phase == phase {
                return;
            }
            st.phase = phase;
            st.revision = st.revision.wrapping_add(1).max(1);
            st.menu_dirty = true;
            st.revision
        };
        self.emit_menu_updated(revision);
        self.emit_tooltip_updated();
    }

    pub fn set_window_visible(&self, visible: bool) {
        let revision = {
            let mut st = self.state.borrow_mut();
            if st.window_visible == visible {
                return;
            }
            st.window_visible = visible;
            st.revision = st.revision.wrapping_add(1).max(1);
            st.menu_dirty = true;
            st.revision
        };
        self.emit_menu_updated(revision);
    }

    pub fn shutdown(&self) {
        if let Some(mut registration) = self.registration.borrow_mut().take() {
            registration.unregister();
        }
    }

    fn emit_menu_updated(&self, revision: u32) {
        if let Some(registration) = self.registration.borrow().as_ref() {
            let _ = registration.bus.emit_signal(
                None,
                MENU_PATH,
                MENU_IFACE,
                "LayoutUpdated",
                Some(&(revision, MENU_ROOT_ID).to_variant()),
            );
        }
    }

    fn emit_tooltip_updated(&self) {
        if let Some(registration) = self.registration.borrow().as_ref() {
            let _ = registration
                .bus
                .emit_signal(None, ITEM_PATH, ITEM_IFACE, "NewToolTip", None);
        }
    }
}

fn dispatch_menu_event(id: i32, event_id: &str, on_toggle: &Rc<dyn Fn()>, on_quit: &Rc<dyn Fn()>) {
    if event_id != "clicked" {
        return;
    }
    match id {
        MENU_TOGGLE_ID => {
            trace!("tray.menu_toggle");
            on_toggle();
        }
        MENU_QUIT_ID => {
            trace!("tray.menu_quit");
            on_quit();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn dbus_xml_parses_with_expected_interfaces() {
        let item = gio::DBusNodeInfo::for_xml(ITEM_XML).unwrap();
        let iface = item.lookup_interface(ITEM_IFACE).unwrap();
        assert!(iface.lookup_method("Activate").is_some());
        assert!(iface.lookup_method("ProvideXdgActivationToken").is_some());
        assert!(iface.lookup_property("IconName").is_some());
        assert!(iface.lookup_property("Menu").is_some());
        assert!(iface.lookup_property("ToolTip").is_some());

        let menu = gio::DBusNodeInfo::for_xml(MENU_XML).unwrap();
        let menu_iface = menu.lookup_interface(MENU_IFACE).unwrap();
        assert!(menu_iface.lookup_method("GetLayout").is_some());
        assert!(menu_iface.lookup_method("GetGroupProperties").is_some());
        assert!(menu_iface.lookup_method("Event").is_some());
        assert!(menu_iface.lookup_method("AboutToShow").is_some());
    }

    #[test]
    fn status_notifier_properties_have_spec_signatures() {
        let state = TrayState::new(false);
        assert_eq!(item_property(&state, "Category").type_().as_str(), "s");
        assert_eq!(
            item_property(&state, "Id").get::<String>().as_deref(),
            Some("just-whisper")
        );
        assert_eq!(
            item_property(&state, "IconName").get::<String>().as_deref(),
            Some(ICON_NAME)
        );
        assert_eq!(
            item_property(&state, "Status").get::<String>().as_deref(),
            Some("Active")
        );
        assert_eq!(item_property(&state, "Menu").type_().as_str(), "o");
        assert_eq!(
            item_property(&state, "IconPixmap").type_().as_str(),
            "a(iiay)"
        );
        assert_eq!(
            item_property(&state, "ToolTip").type_().as_str(),
            "(sa(iiay)ss)"
        );
    }

    #[test]
    fn dbusmenu_variants_match_spec_and_reflect_state() {
        let mut state = TrayState::new(false);
        let layout = menu_layout_node(&state, MENU_ROOT_ID, -1, &[]);
        assert_eq!(layout.type_().as_str(), "(ia{sv}av)");

        let toggle_label = menu_single_property(&state, MENU_TOGGLE_ID, "label");
        assert_eq!(toggle_label.type_().as_str(), "(v)");
        let inner = toggle_label.child_value(0).as_variant().unwrap();
        assert_eq!(inner.get::<String>().as_deref(), Some("Ayarları aç"));

        state.window_visible = true;
        state.phase = engine::RECORDING;
        let toggle_label = menu_single_property(&state, MENU_TOGGLE_ID, "label");
        let inner = toggle_label.child_value(0).as_variant().unwrap();
        assert_eq!(inner.get::<String>().as_deref(), Some("Ayarları gizle"));

        let status_label = menu_single_property(&state, MENU_STATUS_ID, "label");
        let inner = status_label.child_value(0).as_variant().unwrap();
        assert_eq!(
            inner.get::<String>().as_deref(),
            Some("Just Whisper · Kaydediliyor…")
        );

        let group = menu_group_properties(&state, &[MENU_STATUS_ID, MENU_QUIT_ID], &[]);
        assert_eq!(group.type_().as_str(), "(a(ia{sv}))");
    }

    #[test]
    fn menu_events_dispatch_only_on_click() {
        let toggles = Rc::new(Cell::new(0));
        let quits = Rc::new(Cell::new(0));
        let on_toggle: Rc<dyn Fn()> = {
            let t = toggles.clone();
            Rc::new(move || t.set(t.get() + 1))
        };
        let on_quit: Rc<dyn Fn()> = {
            let q = quits.clone();
            Rc::new(move || q.set(q.get() + 1))
        };

        dispatch_menu_event(MENU_TOGGLE_ID, "hovered", &on_toggle, &on_quit);
        assert_eq!(toggles.get(), 0);
        dispatch_menu_event(MENU_TOGGLE_ID, "clicked", &on_toggle, &on_quit);
        assert_eq!(toggles.get(), 1);
        dispatch_menu_event(MENU_QUIT_ID, "clicked", &on_toggle, &on_quit);
        assert_eq!(quits.get(), 1);
        dispatch_menu_event(MENU_STATUS_ID, "clicked", &on_toggle, &on_quit);
        assert_eq!(toggles.get(), 1);
        assert_eq!(quits.get(), 1);
    }
}
