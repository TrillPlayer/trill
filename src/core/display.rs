//! Server-side menus for the Boom and Squeezebox 2/3 VFD. Their remotes and
//! front panels send SlimProto events. Menu requests use the same commands
//! and access checks as screen-equipped SqueezePlay devices.

use super::vfd::{Panel, Screen};
use super::{Core, CoreMsg, Mode};
use crate::access::Via;
use bytes::Bytes;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PAGE_SIZE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Up, Down, Left, Right, Home, Music, Now, Favourites, Play, Pause, Next, Previous,
    Add, Power, PowerOn, PowerOff, VolumeUp, VolumeDown, Mute, Repeat, Shuffle, Sleep,
}

impl Key {
    pub(super) fn infrared(code: u32) -> Option<Self> {
        match code {
            0x7689e01f => Some(Self::Up),
            0x7689b04f => Some(Self::Down),
            0x7689906f => Some(Self::Left),
            0x7689d02f => Some(Self::Right),
            0x768922dd => Some(Self::Home),
            0x7689708f | 0x7689728d => Some(Self::Music),
            0x76897887 | 0x7689a25d => Some(Self::Now),
            0x768918e7 | 0x7689e21d => Some(Self::Favourites),
            0x768910ef => Some(Self::Play),
            0x768920df => Some(Self::Pause),
            0x7689a05f => Some(Self::Next),
            0x7689c03f => Some(Self::Previous),
            0x7689609f => Some(Self::Add),
            0x768940bf => Some(Self::Power),
            0x76898f70 => Some(Self::PowerOn),
            0x76898778 => Some(Self::PowerOff),
            0x7689807f => Some(Self::VolumeUp),
            0x768900ff => Some(Self::VolumeDown),
            0x7689c43b => Some(Self::Mute),
            0x768938c7 => Some(Self::Repeat),
            0x7689d827 => Some(Self::Shuffle),
            0x7689b847 => Some(Self::Sleep),
            _ => None,
        }
    }

    pub(super) fn front_panel(code: u32) -> Option<Self> {
        match code {
            0x1000a => Some(Self::Power),
            0x1000b | 0x1005a => Some(Self::Up),
            0x1000c | 0x1005b => Some(Self::Down),
            0x1000d => Some(Self::Left),
            0x1000e => Some(Self::Right),
            0x10010 => Some(Self::Previous),
            0x10011 => Some(Self::Next),
            0x10012 => Some(Self::Play),
            0x10013 => Some(Self::Add),
            0x10015 => Some(Self::Now),
            0x10017 => Some(Self::Pause),
            0x10018 => Some(Self::Music),
            0x10019 => Some(Self::VolumeUp),
            0x1001a => Some(Self::VolumeDown),
            0x10029 => Some(Self::Sleep),
            _ => None,
        }
    }

    pub(super) fn repeats(self) -> bool {
        matches!(self, Self::Up | Self::Down | Self::VolumeUp | Self::VolumeDown)
    }
}

#[derive(Clone)]
enum List {
    Home,
    Music,
    Queue,
    Remote(Vec<String>),
}

impl List {
    fn request(&self, offset: usize) -> Option<Vec<String>> {
        match self {
            Self::Home | Self::Music => None,
            Self::Queue => Some(vec!["status".into(), offset.to_string(), PAGE_SIZE.to_string(), "tags:a".into()]),
            Self::Remote(args) => {
                let mut args = args.clone();
                if matches!(args.first().map(String::as_str), Some("radio" | "bbc" | "browselibrary" | "podcasts" | "apple-podcasts"))
                    && args.get(1).is_some_and(|command| command == "items")
                {
                    args.splice(2..2, [offset.to_string(), PAGE_SIZE.to_string()]);
                }
                if args.first().is_some_and(|command| command == "radio") {
                    args.push("display:vfd".into());
                }
                Some(args)
            }
        }
    }
}

#[derive(Clone)]
enum Action {
    Open(List),
    Now,
    Command(Vec<String>, bool),
}

struct Row {
    title: String,
    subtitle: String,
    enter: Option<Action>,
    play: Option<Action>,
    add: Option<Action>,
}

impl Row {
    fn simple(title: &str, action: Action) -> Self {
        Self { title: title.into(), subtitle: String::new(), enter: Some(action), play: None, add: None }
    }

    fn from_menu(item: &Value) -> Option<Self> {
        if item.get("input").is_some() { return None; }
        let text = item["text"].as_str()?;
        let (title, subtitle) = text.split_once('\n').unwrap_or((text, ""));
        let actions = &item["actions"];
        Some(Self {
            title: title.into(),
            subtitle: subtitle.replace('\n', " "),
            enter: menu_action(&actions["go"]),
            play: menu_action(&actions["play"]),
            add: menu_action(&actions["add"]),
        })
    }
}

fn remote(args: &[&str]) -> List {
    List::Remote(args.iter().map(|s| s.to_string()).collect())
}

fn menu_action(value: &Value) -> Option<Action> {
    let mut args: Vec<String> = value["cmd"].as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).collect();
    if let Some(params) = value["params"].as_object() {
        args.extend(params.iter().map(|(key, value)| format!("{key}:{}", crate::http::value_to_arg(value))));
    }
    if args.is_empty() { return None; }
    if args.get(1).is_some_and(|s| s == "items") {
        Some(Action::Open(List::Remote(args)))
    } else {
        Some(Action::Command(args, value["nextWindow"] == "nowPlaying"))
    }
}

struct Page {
    source: List,
    title: String,
    rows: Vec<Row>,
    offset: usize,
    count: usize,
    cursor: usize,
    loading: Option<usize>,
}

impl Page {
    fn new(source: List, title: String) -> Self {
        let open = |title: &str, source| Row::simple(title, Action::Open(source));
        let rows = match &source {
            List::Home => vec![
                Row::simple("Now Playing", Action::Now),
                open("My Music", List::Music),
                open("Audiobooks", remote(&["browselibrary", "items", "mode:booksmenu", "menu:1"])),
                open("Favourites", remote(&["favorites", "items"])),
                open("Radio", remote(&["radio", "items", "menu:1"])),
                open("Queue", List::Queue),
            ],
            List::Music => [
                ("Artists", "mode:artists"),
                ("Albums", "mode:albums"),
                ("Genres", "mode:genres"),
                ("Recently added", "sort:new"),
            ].into_iter().map(|(label, option)| open(label, remote(&[
                "browselibrary", "items", "menu:1", "mode:albums", option,
            ]))).collect(),
            _ => vec![],
        };
        Self { source, title, count: rows.len(), rows, offset: 0, cursor: 0, loading: None }
    }

    fn current(&self) -> Option<&Row> {
        self.cursor.checked_sub(self.offset).and_then(|i| self.rows.get(i))
    }

    fn screen(&self) -> Screen {
        if let Some(row) = self.current() {
            let heading = if row.subtitle.is_empty() { &self.title } else { &row.subtitle };
            let mut screen = Screen::lines(heading, &row.title);
            screen.detail = format!("{}/{}", self.cursor + 1, self.count);
            screen
        } else {
            Screen::lines(&self.title, if self.loading.is_some() { "Loading..." } else { "Nothing here" })
        }
    }
}

pub(super) struct LegacyDisplay {
    panel: Panel,
    menu: Vec<Page>,
    now_playing: bool,
    last_key: Instant,
    request: u64,
    knob: Option<i32>,
    notice: Option<(String, Instant)>,
    screen: Screen,
    screen_since: Instant,
    last_frame: Bytes,
    last_brightness: Option<u16>,
    now_lines: Screen,
    next_now_refresh: Instant,
}

impl LegacyDisplay {
    pub(super) fn for_device(id: u8) -> Option<Self> {
        let now = Instant::now();
        Some(Self {
            panel: Panel::for_device(id)?,
            menu: vec![Page::new(List::Home, "Trill".into())],
            now_playing: false,
            last_key: now,
            request: 0,
            knob: None,
            notice: None,
            screen: Screen::default(),
            screen_since: now,
            last_frame: Bytes::new(),
            last_brightness: None,
            now_lines: Screen::default(),
            next_now_refresh: now,
        })
    }

    pub(super) fn name(&self) -> &'static str { self.panel.name() }

    fn message(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now() + Duration::from_secs(3)));
    }
}

impl Core {
    pub fn refresh_plugin_menus(&mut self) {
        for player in self.players.values_mut() {
            if let Some(display) = &mut player.display
                && let Some(home) = display.menu.first_mut()
            {
                let cursor = home.cursor;
                *home = Page::new(List::Home, "Trill".into());
                home.cursor = cursor.min(home.count.saturating_sub(1));
                display.menu.truncate(1);
                display.request = display.request.wrapping_add(1);
            }
        }
    }

    pub(super) fn display_knob(&mut self, id: &str, position: i32) {
        let Some(display) = self.players.get_mut(id).and_then(|p| p.display.as_mut()) else { return };
        let old = display.knob.replace(position).unwrap_or(0);
        self.send(id, crate::slimproto::frame(b"knoa", &[]));
        let delta = position.saturating_sub(old).clamp(-30, 30);
        if delta != 0 {
            self.display_move(id, delta);
        }
    }

    pub(super) fn display_key(&mut self, id: &str, key: Key) {
        if matches!(key, Key::Power | Key::PowerOn | Key::PowerOff) {
            let Some(player) = self.players.get(id) else { return };
            let on = key == Key::PowerOn || (key == Key::Power && !player.power);
            let result = self.cmd_power(id, on);
            if let Some(display) = self.players.get_mut(id).and_then(|p| p.display.as_mut()) {
                if let Err(e) = result { display.message(e); }
                display.last_key = Instant::now();
            }
            self.paint_display(id);
            return;
        }
        let Some(player) = self.players.get(id).filter(|p| p.power && p.display.is_some()) else { return };
        let was_now = player.display.as_ref().is_some_and(|d| d.now_playing);
        if matches!(key, Key::Up | Key::Down) {
            self.display_move(id, if key == Key::Up { -1 } else { 1 });
            return;
        }
        let display = self.players.get_mut(id).unwrap().display.as_mut().unwrap();
        display.last_key = Instant::now();
        display.notice = None;
        match key {
            Key::Home => {
                display.menu.truncate(1);
                display.menu[0].cursor = 0;
                display.now_playing = false;
            }
            Key::Music | Key::Favourites => {
                let music = key == Key::Music;
                let source = if music { List::Music } else { remote(&["favorites", "items"]) };
                display.menu.truncate(1);
                self.display_open(id, source, if music { "My Music" } else { "Favourites" }.into());
            }
            Key::Now => display.now_playing = true,
            Key::Left => {
                if was_now {
                    display.now_playing = false;
                } else if display.menu.len() > 1 {
                    display.menu.pop();
                    if let Some(parent) = display.menu.last_mut() { parent.loading = None; }
                }
                self.display_fetch(id);
            }
            Key::Right | Key::Play | Key::Add => {
                let row = display.menu.last().and_then(Page::current);
                let action = match (was_now, key) {
                    (true, Key::Right) => Some(Action::Open(List::Queue)),
                    (true, _) => None,
                    (_, Key::Play) => row.and_then(|r| r.play.as_ref().or_else(|| r.enter.as_ref().filter(|a| matches!(a, Action::Command(_, true))))).cloned(),
                    (_, Key::Add) => row.and_then(|r| r.add.clone()),
                    _ => row.and_then(|r| r.enter.clone()),
                };
                if let Some(action) = action {
                    match action {
                        Action::Now => display.now_playing = true,
                        Action::Open(list) => {
                            let label = if was_now { "Queue".into() } else { row.unwrap().title.clone() };
                            self.display_open(id, list, label);
                        }
                        Action::Command(args, show_now) => self.display_command(id, args, show_now, key == Key::Add),
                    }
                } else if was_now && key == Key::Play {
                    self.cmd_play(id);
                }
            }
            Key::Pause => self.cmd_pause(id, None),
            Key::Next | Key::Previous => self.cmd_jump_rel(id, if key == Key::Next { 1 } else { -1 }),
            Key::VolumeUp | Key::VolumeDown | Key::Mute => {
                if key == Key::Mute {
                    self.cmd_mute(id, None);
                } else {
                    self.cmd_volume_rel(id, if key == Key::VolumeUp { 2 } else { -2 });
                }
                let volume = self.output_volume(id);
                self.players.get_mut(id).unwrap().display.as_mut().unwrap().message(format!("Volume {volume}"));
            }
            Key::Repeat => self.cmd_repeat(id, None),
            Key::Shuffle => self.cmd_shuffle(id, None),
            Key::Sleep => {
                self.cmd_sleep(id, 30 * 60);
                self.players.get_mut(id).unwrap().display.as_mut().unwrap().message("Sleep in 30 minutes");
            }
            _ => {}
        }
        if matches!(key, Key::Play | Key::Pause | Key::Next | Key::Previous) { self.book_touched(id); }
        self.paint_display(id);
    }

    fn display_open(&mut self, id: &str, source: List, title: String) {
        let display = self.players.get_mut(id).unwrap().display.as_mut().unwrap();
        display.now_playing = false;
        display.menu.push(Page::new(source, title));
        self.display_fetch(id);
    }

    fn display_move(&mut self, id: &str, delta: i32) {
        let Some(display) = self.players.get_mut(id).filter(|p| p.power).and_then(|p| p.display.as_mut()) else { return };
        if display.now_playing {
            display.now_playing = false;
        } else if let Some(page) = display.menu.last_mut() {
            if page.count > 0 {
                page.cursor = (page.cursor as i64 + i64::from(delta)).rem_euclid(page.count as i64) as usize;
            }
        }
        display.notice = None;
        display.last_key = Instant::now();
        self.display_fetch(id);
        self.paint_display(id);
    }

    fn display_fetch(&mut self, id: &str) {
        let player = self.players.get_mut(id).unwrap();
        let display = player.display.as_mut().unwrap();
        let page = display.menu.last_mut().unwrap();
        let offset = page.cursor / PAGE_SIZE * PAGE_SIZE;
        if page.current().is_some() || page.loading == Some(offset) { return; }
        let Some(args) = page.source.request(offset) else { return };
        let Some(conn) = &player.conn else { return };
        display.request = display.request.wrapping_add(1);
        let (request, depth, conn_id, ip) = (display.request, display.menu.len(), conn.id, conn.ip);
        let display = player.display.as_mut().unwrap();
        let page = display.menu.last_mut().unwrap();
        let queue = matches!(page.source, List::Queue);
        page.loading = Some(offset);
        let server = self.server.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let caller = crate::access::identify(&server, ip, Via::Cli, None, None).await;
            let result = crate::commands::execute(&server, &caller, Some(&id), &args).await;
            server.core(CoreMsg::Call(Box::new(move |core| {
                let Some(display) = core.players.get_mut(&id).filter(|p| p.conn.as_ref().is_some_and(|c| c.id == conn_id))
                    .and_then(|p| p.display.as_mut()).filter(|d| d.request == request && d.menu.len() == depth) else { return };
                let page = display.menu.last_mut().unwrap();
                if page.loading != Some(offset) { return; }
                page.loading = None;
                match result {
                    Ok(value) => {
                        if queue {
                            page.count = value["playlist_tracks"].as_u64().unwrap_or(0) as usize;
                            page.offset = offset;
                            page.rows = value["playlist_loop"].as_array().into_iter().flatten().enumerate().map(|(index, item)| {
                                let position = offset + index;
                                let action = Action::Command(vec!["playlist".into(), "index".into(), position.to_string()], true);
                                let mut row = Row::simple(item["title"].as_str().unwrap_or("Untitled"), action);
                                row.play = row.enter.clone();
                                row.subtitle = item["artist"].as_str().unwrap_or("").into();
                                row
                            }).collect();
                        } else {
                            let items = value["item_loop"].as_array();
                            page.offset = value["offset"].as_u64().unwrap_or(0) as usize;
                            page.rows = items.into_iter().flatten().filter_map(Row::from_menu).collect();
                            let count = value["count"].as_u64().unwrap_or(0) as usize;
                            page.count = if items.is_some_and(|items| items.len() == count) { page.rows.len() } else { count };
                            if let Some(title) = value["window"]["text"].as_str() { page.title = title.into(); }
                        }
                        page.cursor = page.cursor.min(page.count.saturating_sub(1));
                    }
                    Err(e) => display.message(e),
                }
                core.paint_display(&id);
            })));
        });
    }

    fn display_command(&mut self, id: &str, args: Vec<String>, show_now: bool, added: bool) {
        let Some(conn) = self.players[id].conn.as_ref() else { return };
        let (conn_id, ip) = (conn.id, conn.ip);
        let server = self.server.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let caller = crate::access::identify(&server, ip, Via::Cli, None, None).await;
            let result = crate::commands::execute(&server, &caller, Some(&id), &args).await;
            server.core(CoreMsg::Call(Box::new(move |core| {
                let Some(display) = core.players.get_mut(&id).filter(|p| p.conn.as_ref().is_some_and(|c| c.id == conn_id))
                    .and_then(|p| p.display.as_mut()) else { return };
                match result {
                    Err(e) => display.message(e),
                    Ok(_) if show_now => {
                        display.now_playing = true;
                        display.next_now_refresh = Instant::now();
                    }
                    Ok(_) if added => display.message("Added to queue"),
                    _ => {}
                }
                core.paint_display(&id);
            })));
        });
    }

    pub(super) fn paint_display(&mut self, id: &str) {
        let Some(player) = self.players.get(id).filter(|p| p.conn.is_some()) else { return };
        let Some(display) = player.display.as_ref() else { return };
        let now = Instant::now();
        let power = player.power;
        let mode = self.players[&self.master_of(id)].mode;
        let show_now = power && (display.now_playing || (mode == Mode::Play && now.duration_since(display.last_key) >= Duration::from_secs(15)));
        let refreshed = if show_now && display.next_now_refresh <= now {
            Some(self.display_now_screen(id, mode))
        } else { None };
        let display = self.players.get_mut(id).unwrap().display.as_mut().unwrap();
        if let Some(screen) = refreshed {
            display.next_now_refresh = now + Duration::from_secs(1);
            display.now_lines = screen;
            display.now_playing = true;
        }
        let screen = if let Some((text, _)) = display.notice.as_ref().filter(|(_, end)| *end > now) {
            Screen::lines("Trill", text)
        } else if !power {
            let local = chrono::Local::now();
            Screen::lines(local.format("%a %d %b").to_string(), local.format("%H:%M").to_string())
        } else if show_now {
            Screen { heading: display.now_lines.heading.clone(), text: display.now_lines.text.clone(),
                detail: display.now_lines.detail.clone(), progress: display.now_lines.progress }
        } else {
            display.menu.last().unwrap().screen()
        };
        if (screen.text.as_str(), screen.heading.as_str()) != (display.screen.text.as_str(), display.screen.heading.as_str()) {
            display.screen_since = now;
        }
        display.screen = screen;
        let frame = display.panel.frame(&display.screen, now.duration_since(display.screen_since));
        let brightness = display.panel.brightness(power);
        let update_brightness = display.last_brightness != Some(brightness);
        let redraw = display.last_frame != frame;
        display.last_brightness = Some(brightness);
        if redraw { display.last_frame = frame.clone(); }
        if update_brightness {
            self.send(id, crate::slimproto::frame(b"grfb", &brightness.to_be_bytes()));
        }
        if redraw { self.send(id, frame); }
    }

    fn display_now_screen(&self, id: &str, mode: Mode) -> Screen {
        let status = self.status(id, None, 1, "a", true);
        let item = &status["playlist_loop"][0];
        let title = item["title"].as_str().unwrap_or("Nothing playing");
        let artist = item["artist"].as_str().filter(|s| !s.is_empty());
        let heading = artist.unwrap_or(if mode == Mode::Pause { "Paused" } else { "Now Playing" });
        let mut screen = Screen::lines(heading, title);
        if mode == Mode::Pause { screen.detail = "Paused".into(); }
        else if mode == Mode::Play && let Some(duration) = status["duration"].as_f64().filter(|d| *d > 0.0) {
            let at = status["time"].as_f64().unwrap_or(0.0);
            screen.detail = crate::library::books::hms((at * 1000.0) as u64);
            screen.progress = Some(((at * 1000.0) as u32, (duration * 1000.0) as u32));
        }
        screen
    }

    pub fn display_lines(&self, id: &str) -> Value {
        match self.players.get(id).and_then(|p| p.display.as_ref()) {
            Some(d) => json!({"_line1": d.screen.heading, "_line2": d.screen.text}),
            None => json!({"_line1": "", "_line2": ""}),
        }
    }
}
