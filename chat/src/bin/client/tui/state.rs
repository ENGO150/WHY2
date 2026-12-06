/*
This is part of WHY2
Copyright (C) 2022-2026 Václav Šmejkal

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
*/

//! # UI State
//!
//! [`App`] is the whole state of the terminal UI: the message pane and its parked panes, the
//! sidebar's rosters, the overlays, pictures and their loading, the selection, and the session's
//! lifecycle. Everything else in the TUI reads or mutates it; only [`draw`](super::draw) turns it
//! into a frame.
//!
//! # The Message Pane
//! Entries are stored unrendered ([`Entry`]) and wrapped on demand into rows, cached per pane
//! width and per *generation* — anything that changes how entries render bumps the generation.
//! The scroll offset is in wrapped rows, `None` meaning stuck to the bottom. The pane being read
//! is [`App::messages`]; every other channel's scrollback is parked in [`App::panes`] and keeps
//! filling while we are away.
//!
//! # Pictures
//! A picture is an animation of one or more frames ([`Fitted`]). Its rows are reserved at wrap
//! time from its dimensions alone; it is only fitted to the pane and handed to the terminal while
//! within reach of the view ([`App::load_visible`]), and put down again when it leaves. Pictures
//! not yet loaded are fetched from the cache or the server as they come within reach, a few at a
//! time ([`App::take_attachment_requests`]).

use std::
{
    mem,
    iter,
    cmp::Reverse,
    time::Instant,
    collections::
    {
        BTreeMap,
        BTreeSet,
        HashMap,
        VecDeque,
    },
};

use ratatui::
{
    layout::Rect,
    style::{ Color, Style },
    text::{ Line, Span },
};

use unicode_width::UnicodeWidthChar;

use image::{ DynamicImage, Rgba };

use ratatui_image::
{
    FontSize,
    FilterType,
    picker::{ Capability, Picker, cap_parser::QueryStdioOptions },
    protocol::{ StatefulProtocol, StatefulProtocolType },
};

use crate::
{
    t,
    tn,
    consts as chat_consts,
    config,
    misc,
    role::Role,
    options::{ self, LoginState },
    network::
    {
        codes::
        {
            MessageColors,
            OnlineUser,
            Device,
            VoiceNote,
        },
        client::
        {
            self,
            VoiceUser,
            image::{ Animation, ImageFrame },
        },
    },
};

#[cfg(feature = "client_voice")]
use crate::network::voice::client::
{
    options as voice_options,
    message as voice_message,
    sfx,
};

#[cfg(feature = "client_screen")]
use crate::network::screen::client::options as screen_options;

use super::
{
    consts,
    account::Account,
    input::InputBuffer,
    login::{ Login, Reconnect, Stage },
    palette::{ self, Palette },
    settings::Settings,
    tofu::Prompt,
    theme::{ self, Theme },
};

//ENUMS
/// One entry of the message pane.
pub enum Entry //ONE ROW OF HISTORY
{
    /// Already styled text: the client's own output, notices, block commands.
    Line(Line<'static>), //ALREADY STYLED - CLIENT OUTPUT, NOTICES, BLOCK COMMANDS

    //A CHAT MESSAGE, STORED UNRENDERED
    /// A live chat message.
    Message
    {
        username: String,
        id: usize,
        message_id: u64,
        timestamp: Option<u64>, //UNIX SECONDS
        text: String,
        colors: MessageColors,
        reply: Option<u64>,     //THE MESSAGE IT ANSWERS
        hearts: Vec<String>,    //WHO HEARTED IT
        edited: bool,           //CHANGED SINCE SENT
        pinned: bool,           //PINNED BY A MODERATOR
    },

    //A REPLAYED MESSAGE, WITHOUT A CLIENT ID
    /// A replayed history message, which has no session id.
    History
    {
        username: String,
        message_id: u64,
        timestamp: Option<u64>,
        text: String,
        colors: MessageColors,
        reply: Option<u64>,
        hearts: Vec<String>,
        edited: bool,
        pinned: bool,
    },

    //A PRIVATE MESSAGE, STORED UNRENDERED
    /// A private message.
    Private
    {
        /// `true` if we sent it to `username`, `false` if it came from them.
        sent: bool,
        message_id: u64,
        reply: Option<u64>,
        hearts: Vec<String>,
        edited: bool, //TO username, ELSE FROM
        username: String,
        /// The remote sender's ID for an incoming message.
        sender_id: Option<usize>,
        /// Its lobby cursor and private id, for a replayed one.
        position: Option<(u64, u64)>,
        /// When it was sent, for a replayed one.
        timestamp: Option<u64>,
        text: String,
        colors: MessageColors,
    },

    //A TRANSFER AND HOW FAR IT HAS GOT
    /// A file transfer and its progress.
    Transfer(Transfer),

    //AN ATTACHMENT AND ITS OPTIONAL IMAGE PREVIEW
    /// An attachment and its optional image preview.
    Attachment
    {
        username: String,
        filename: String,
        message_id: u64,
        timestamp: Option<u64>,
        username_color: Option<u8>, //THE SENDER'S, LIKE A MESSAGE'S
        /// What to ask the server for.
        hash: Option<[u8; 32]>,     //WHAT TO ASK THE SERVER FOR
        /// Its loading state.
        picture: Picture,
        hearts: Vec<String>,
        pinned: bool,
    },

    //A VOICE MESSAGE AND ITS BUTTON
    /// A voice message and its play button.
    Voice
    {
        username: String,
        message_id: u64,
        timestamp: Option<u64>,
        username_color: Option<u8>,
        voice: VoiceNote,
        playback: Playback,
        hearts: Vec<String>,
        pinned: bool,
    },
}

impl Entry
{
    /// Returns the server's message id, if this is a message.
    pub fn message_id(&self) -> Option<u64> //THE SERVER'S ID, IF IT IS A MESSAGE
    {
        match self
        {
            Entry::Message { message_id, .. } | Entry::History { message_id, .. } | Entry::Attachment { message_id, .. }
                | Entry::Voice { message_id, .. } | Entry::Private { message_id, .. } => Some(*message_id),
            _ => None,
        }
    }

    /// Returns a replayed entry's place in the shared timeline.
    fn history_position(&self) -> Option<(u64, bool, u64)> //PRIVATE MESSAGES PRECEDE THEIR LOBBY CURSOR
    {
        match self
        {
            Entry::Private { position: Some((before, id)), .. } => Some((*before, false, *id)),
            Entry::History { message_id, .. } | Entry::Attachment { message_id, .. }
                | Entry::Voice { message_id, .. } => Some((*message_id, true, 0)),
            _ => None,
        }
    }

    /// Returns the author, if this is a message.
    pub fn username(&self) -> Option<&str> //WHO SAID IT, IF IT IS A MESSAGE
    {
        match self
        {
            Entry::Message { username, .. } | Entry::History { username, .. } | Entry::Attachment { username, .. }
                | Entry::Voice { username, .. } | Entry::Private { username, .. } => Some(username),
            _ => None,
        }
    }

    /// Returns who hearted it.
    pub fn hearts(&self) -> &[String] //WHO HEARTED IT
    {
        match self
        {
            Entry::Message { hearts, .. } | Entry::History { hearts, .. } | Entry::Attachment { hearts, .. }
                | Entry::Voice { hearts, .. } | Entry::Private { hearts, .. } => hearts,
            _ => &[],
        }
    }

    /// Replaces who hearted it.
    fn set_hearts(&mut self, new: Vec<String>) //REPLACE WHO HEARTED IT
    {
        if let Entry::Message { hearts, .. } | Entry::History { hearts, .. } | Entry::Attachment { hearts, .. }
            | Entry::Voice { hearts, .. } | Entry::Private { hearts, .. } = self { *hearts = new; }
    }

    /// Returns whether a moderator pinned it.
    pub fn pinned(&self) -> bool //PINNED BY A MODERATOR
    {
        matches!(self, Entry::Message { pinned: true, .. } | Entry::History { pinned: true, .. } | Entry::Attachment { pinned: true, .. }
            | Entry::Voice { pinned: true, .. })
    }

    /// Pins or unpins it.
    fn set_pinned(&mut self, new: bool) //PIN OR UNPIN IT
    {
        if let Entry::Message { pinned, .. } | Entry::History { pinned, .. } | Entry::Attachment { pinned, .. }
            | Entry::Voice { pinned, .. } = self { *pinned = new; }
    }

    /// Returns whether it was edited since it was sent.
    pub fn edited(&self) -> bool //CHANGED SINCE SENT
    {
        matches!(self, Entry::Message { edited: true, .. } | Entry::History { edited: true, .. } | Entry::Private { edited: true, .. })
    }

    /// Rewords it and marks it edited.
    fn set_text(&mut self, new: String) //REWORD IT
    {
        if let Entry::Message { text, edited, .. } | Entry::History { text, edited, .. } | Entry::Private { text, edited, .. } = self
        {
            *text = new;
            *edited = true;
        }
    }

    /// Returns the message it replies to.
    pub fn reply(&self) -> Option<u64> //THE MESSAGE IT ANSWERS
    {
        match self
        {
            Entry::Message { reply, .. } | Entry::History { reply, .. } | Entry::Private { reply, .. } => *reply,
            _ => None,
        }
    }

    /// Returns whether it takes part in the alternating stripes (somebody's message, not our output).
    pub fn striped(&self) -> bool //WHETHER IT TAKES PART IN THE STRIPES
    {
        matches!(self, Entry::Message { .. } | Entry::History { .. } | Entry::Private { .. } | Entry::Attachment { .. } | Entry::Voice { .. })
    }
}

//WHAT THERE IS TO DRAW UNDER A CAPTION
/// What there is to draw under a picture's caption.
pub enum Picture
{
    /// Not asked for; drawn as a `[ show ]` button.
    Absent,            //NOT ASKED FOR YET
    /// Loaded once it comes within reach.
    Deferred,          //LOADED ONCE IT IS ON SCREEN
    /// Asked for, not here yet.
    Waiting,           //ASKED FOR, NOT HERE YET
    /// The server does not have it any more.
    Gone,              //THE SERVER DOES NOT HAVE IT ANY MORE
    /// Decoded and ready.
    Ready(Box<Fitted>),
}

//THE CONTENT A PLAY COMMAND RESOLVED
/// A voice clip or an ordinary audio/video attachment.
pub enum PlaybackSource
{
    Voice([u8; 32]),
    Attachment([u8; 32]),
}

//WHERE A VOICE MESSAGE'S PLAYBACK IS
/// Where a voice message's playback is.
#[derive(Clone, Copy, PartialEq)]
pub enum Playback
{
    /// Not playing.
    Idle,          //NOT PLAYING
    /// Requested, not started yet.
    Loading,       //ASKED FOR, NOT STARTED YET
    /// Playing, this many seconds in.
    Playing(u32),  //SECONDS IN
    /// The server does not have it any more.
    Gone,          //THE SERVER DOES NOT HAVE IT ANY MORE
}

//STRUCTS
/// A file transfer, in or out.
pub struct Transfer //A FILE ON ITS WAY, IN OR OUT
{
    /// The transfer id progress reports name.
    pub uid: u64,              //WHAT A PROGRESS TICK NAMES
    /// Whether it is an upload.
    pub upload: bool,          //WHICH WAY IT GOES
    /// The file's name.
    pub filename: String,
    /// Bytes done.
    pub done: u64,
    /// Bytes in total.
    pub total: u64,
    /// `None` while it runs, then whether it succeeded.
    pub outcome: Option<bool>, //None WHILE IT RUNS
}

/// A decoded picture at the size the pane draws it.
pub struct Fitted //A PICTURE AT THE SIZE THE PANE DRAWS IT AT
{
    /// Every frame, kept to fit again at a new pane width.
    pub frames: Animation,                  //THE PICTURE ITSELF, KEPT TO FIT AGAIN AT A NEW PANE WIDTH
    /// Which frame the protocol holds.
    pub current: usize,                     //WHICH FRAME `protocol` HOLDS - A STILL HAS ONLY THE ONE
    /// When the next frame is due.
    pub next: Instant,                      //WHEN THE FRAME AFTER IT IS DUE
    /// Rows it reserves at the current width.
    pub rows: u16,                          //ROWS IT RESERVES AT THAT WIDTH
    /// The width the protocol was fitted to.
    pub fitted: u16,                        //THE WIDTH `protocol` WAS FITTED TO
    /// The terminal protocol; `None` while the picture is out of reach.
    pub protocol: Option<StatefulProtocol>, //None WHILE THE PICTURE IS OFF SCREEN
    /// What is kept of an unloaded protocol, so the terminal's id for the picture survives.
    pub unloaded: Option<Unloaded>,         //THE TERMINAL'S ID FOR IT, KEPT WHILE IT IS
}

//WHAT AN UNLOADED PICTURE KEEPS OF ITS PROTOCOL
/// What an unloaded picture keeps of its protocol: rebuilding with the same type replaces the
/// picture terminal-side instead of leaving the old one behind.
pub struct Unloaded
{
    /// The protocol type, carrying the terminal's id.
    pub kind: StatefulProtocolType,
    /// The background it was built with.
    pub background: Option<Rgba<u8>>,
}

/// Where one picture sits in the wrapped view.
#[derive(Clone, Copy)]
pub struct Placement //WHERE ONE IMAGE SITS IN THE WRAPPED VIEW
{
    /// Index of its entry in [`App::messages`].
    pub entry: usize,  //WHICH App::messages ENTRY IT BELONGS TO
    /// First row of its caption.
    pub caption: u16,  //FIRST ROW OF THE CAPTION
    /// First reserved row, where the caption ends.
    pub row: u16,      //FIRST RESERVED ROW (WHERE THE CAPTION ENDS)
    /// Reserved rows; 0 while there is no picture.
    pub height: u16,   //RESERVED ROWS - 0 WHILE THERE IS NO PICTURE
}

//A DRAG, IN WRAPPED-VIEW ROWS
/// A drag selection, in wrapped-view coordinates so it scrolls with the text.
#[derive(Clone, Copy)]
pub struct Selection
{
    /// Where it started: (wrapped row, pane column).
    pub anchor: (u16, u16), //(ROW IN THE WRAPPED VIEW, COLUMN INSIDE THE PANE)
    /// Where it is now.
    pub cursor: (u16, u16),
    /// Whether a drag ever arrived; a press alone is a click.
    pub dragged: bool,      //A DRAG EVER ARRIVED
}

//PUSH-TO-TALK STATE
/// Push-to-talk state.
#[cfg(feature = "client_voice")]
pub struct Recording
{
    /// The pane in which the recording began.
    pub channel: String,
    /// When the recording started.
    pub started: Instant,
    /// Last press of the key, repeats included.
    pub pressed: Instant, //LAST PRESS OF THE KEY, REPEATS INCLUDED
    /// Whether the key is held down.
    pub held: bool,       //KEY HELD DOWN
    /// Seconds shown on screen.
    pub shown: u32,       //SECONDS ON SCREEN
}

//STRUCTS
/// The whole state of the terminal UI.
pub struct App
{
    //MESSAGE PANE
    /// The pane being read: the channel we are in.
    pub messages: VecDeque<Entry>, //THE PANE BEING LOOKED AT - THE CHANNEL WE ARE STANDING IN
    /// The public channel to restore when leaving a private conversation.
    pub pm_return: Option<String>,
    //Counts and newest unread message ids, by sender.
    unread_pms: HashMap<String, (u64, u64)>,
    //UNREAD LIVE-ONLY MESSAGES ARE ABSENT FROM SERVER SNAPSHOTS
    unread_live_pms: HashMap<String, (u64, u64)>,
    //SERVER SNAPSHOTS ACCOUNT FOR PERSISTED MESSAGES BELOW THIS ID
    private_unread_next: Option<u64>,
    /// Read positions waiting to be sent to the server.
    pub private_reads: HashMap<String, u64>,
    /// Pane key: empty for the lobby, a channel name, or a NUL-prefixed PM username.
    pub channel: String,           //WHICH CHANNEL THAT IS ("" = THE LOBBY)
    /// Every other channel's scrollback, parked while we are away.
    pub panes: HashMap<String, VecDeque<Entry>>, //THE OTHER CHANNELS' SCROLLBACK, PARKED WHILE WE ARE AWAY
    /// Scroll offset in wrapped rows; `None` is stuck to the bottom.
    pub scroll: Option<u16>, //None = STUCK TO THE BOTTOM
    /// Messages that arrived while scrolled away.
    pub unread: usize,       //MESSAGES ARRIVED WHILE SCROLLED AWAY

    //SIDEBAR
    /// Our username.
    pub username: String, //OUR OWN USERNAME (options::get_server_username IS THE SERVER'S NAME)
    /// Our role.
    pub role: Role,       //OUR OWN ROLE
    /// Our username color.
    pub color: Option<u8>, //OUR OWN USERNAME COLOR
    /// Who is connected.
    pub online: Vec<OnlineUser>,
    /// Registered users nobody is connected as, keyed by id with their names and colors.
    pub offline: BTreeMap<usize, (String, Option<u8>)>, //OFFLINE ACCOUNTS BY ID, WITH NAMES AND COLORS
    /// Whether the server discloses offline users at all.
    pub offline_listed: bool, //WHETHER THE SERVER SENDS THEM AT ALL
    /// Usernames banned this session, kept out of the offline roster.
    pub banned: BTreeSet<String>, //BANNED THIS SESSION
    /// What each user joined on, by username.
    pub devices: HashMap<String, Device>, //WHAT EACH USER JOINED ON, KEYED BY USERNAME
    /// Named channels that currently exist.
    pub channels: BTreeSet<String>, //NAMED CHANNELS THE SERVER CURRENTLY HOLDS
    /// What the voice panel draws, built from the roster and the activity.
    pub voice: Vec<VoiceUser>, //WHAT THE VOICE PANEL DRAWS
    /// Who the server says is in voice in our channel, ourselves excluded.
    pub voice_roster: BTreeMap<usize, (String, bool)>, //OTHER VOICE PARTICIPANTS AND THEIR MICROPHONE MUTE STATE
    /// Who the local voice session is hearing, and their ping.
    pub voice_activity: Vec<VoiceUser>, //WHO WE ARE ACTUALLY HEARING
    /// Whether we are in voice.
    pub voice_enabled: bool,

    //CONNECTION (SHOWN IN THE MESSAGE PANE TITLE)
    /// The server address as typed.
    pub address: String,     //AS THE USER TYPED IT - NO IMPLICIT PORT
    /// The server's name, once it has introduced itself.
    pub server_name: String, //THE SERVER'S OWN NAME, ONCE IT HAS INTRODUCED ITSELF

    //THE SERVER'S PICTURE, THE ONE THAT IS BUILT, AND WHERE THE SIDEBAR PUT IT
    /// Hash of the server icon.
    pub server_icon: Option<[u8; 32]>,
    /// The server icon, decoded.
    pub icon: Option<Box<Fitted>>,
    /// Which hash the decoded icon is.
    icon_of: Option<[u8; 32]>,
    /// Where the sidebar put the icon.
    pub icon_area: Rect,
    /// Whether the tick should ask for the icon.
    pub icon_request: bool, //THE TICK ASKS FOR IT

    //INPUT
    /// The current view's input, including its draft and recall history.
    pub input: InputBuffer,
    /// Input buffers parked by pane key for the rest of this session.
    pane_inputs: HashMap<String, InputBuffer>,
    /// Shared commands used to initialize views opened later in the session.
    command_history: Vec<String>,
    /// The slash-command palette.
    pub palette: Palette,
    /// The settings overlay.
    pub settings: Settings, //SETTINGS OVERLAY (CLOSED UNLESS THE USER OPENED IT)
    /// The connect box, while not logged in.
    pub login: Option<Login>, //CONNECT BOX
    /// The server identity prompt.
    pub tofu: Option<Prompt>, //SERVER IDENTITY PROMPT
    /// The account form.
    pub account: Option<Account>, //ACCOUNT FORM
    /// Cached config-driven styling.
    pub theme: Theme,
    /// What the terminal can draw, and its cell size.
    pub picker: Picker, //WHAT THE TERMINAL CAN DRAW, AND HOW BIG ITS CELLS ARE

    //WHERE THE MESSAGE PANE WAS LAST DRAWN
    /// Where the message pane was last drawn.
    pub pane: Rect,
    /// Its scroll offset when it was drawn.
    pub pane_offset: u16,
    /// The drag selection, kept until the next press.
    pub selection: Option<Selection>, //A DRAG-SELECTED RUN OF THE PANE, KEPT UNTIL THE NEXT PRESS

    //A TOAST IN THE CHROME, WHICH EXPIRES
    /// A toast in the pane's border, and when it was raised.
    pub notice: Option<(String, Instant)>,

    //VOICE MESSAGES
    /// The attachment message id (or none for voice), clip hash and elapsed seconds.
    pub playing: Option<(Option<u64>, [u8; 32], u32)>, //WHICH CLIP IS PLAYING, AND HOW MANY SECONDS IN
    /// Whether the terminal reports key releases.
    pub key_release: bool,                //THE TERMINAL REPORTS KEYS BEING LET GO
    /// Push-to-talk state.
    #[cfg(feature = "client_voice")]
    pub recording: Option<Recording>,

    //WHO IS WRITING IN OUR CHANNEL, AND WHEN THEY LAST SAID SO
    /// Who is typing in our channel, and when they last said so.
    pub typing_users: BTreeMap<String, Instant>,
    /// Whether the input changed since the last tick.
    typing: bool,                   //THE LINE CHANGED SINCE THE LAST TICK
    /// When we last told the server we are typing.
    typing_sent: Option<Instant>,   //WHEN WE LAST TOLD THE SERVER

    //REQUEST BOOKKEEPING
    /// Whether the next user list should be printed.
    pub list_requested: bool,
    /// Whether the next screen share list should be printed.
    #[cfg(feature = "client_screen")]
    pub screens_requested: bool,

    //PICTURES TO ASK THE SERVER FOR
    /// Pictures to request from the server.
    pub attachment_requests: Vec<[u8; 32]>,

    //PICTURES THAT SCROLLED INTO VIEW, TO LOAD OUT OF THE CACHE
    /// Pictures that came within reach, to load from the cache.
    pub image_loads: Vec<[u8; 32]>,

    //PICTURES ASKED OF THE SERVER, NOT ANSWERED YET
    /// Pictures requested and not yet answered.
    image_fetching: Vec<[u8; 32]>,

    //LOBBY HISTORY PAGING
    /// Where the first replayed entry sits in the lobby pane.
    history_anchor: Option<usize>,    //WHERE THE FIRST REPLAYED ENTRY SITS IN THE LOBBY PANE
    /// The cursor of the next older page, while there are older ones.
    history_cursor: Option<u64>,      //ITS SERVER INDEX, WHILE OLDER ONES ARE LEFT
    /// Whether a page is in flight.
    history_pending: bool,            //A PAGE WAS ASKED FOR
    /// The page the tick should request.
    pub history_request: Option<u64>, //THE PAGE THE TICK ASKS FOR

    /// The end of the shared replayed history, before live messages and notices.
    history_end: usize,               //ONE PAST THE REPLAYED ENTRIES

    //PRIVATE HISTORY PAGING
    /// The cursor of the next older private page, while there are older ones.
    private_cursor: Option<u64>,      //ITS SERVER INDEX, WHILE OLDER ONES ARE LEFT
    /// The private page the tick should request.
    pub private_request: Option<u64>, //THE PAGE THE TICK ASKS FOR

    //LIFECYCLE
    /// Whether the user asked to quit.
    pub leaving: bool,      //THE USER ASKED TO LEAVE
    /// Whether the user asked to log out.
    pub logging_out: bool,  //THE USER ASKED TO LOG OUT
    /// Why the server is about to drop us.
    pub disconnect_reason: Option<String>, //WHY THE SERVER IS ABOUT TO DROP US
    /// The automatic reconnect after a drop the user did not ask for.
    pub reconnect: Reconnect, //DIALS ITSELF BACK AFTER A DROP THE USER DID NOT ASK FOR
    /// Whether the event loop should drop the dead write half.
    pub drop_stream: bool,  //THE LOOP OWNS THE WRITE HALF
    /// Whether the event loop should stop.
    pub should_quit: bool,
    /// The process exit code.
    pub exit_code: i32,
    /// Printed on the normal screen after the terminal is restored.
    pub quit_message: Option<String>, //PRINTED ON THE NORMAL SCREEN AFTER TEARDOWN
    /// Whether the next tick should draw.
    pub dirty: bool,

    //WHAT THE LAST FRAME DREW OVER THE PANE
    /// Rects of the boxes the last frame drew over the pane.
    overlays: Vec<Rect>,
    /// Each picture row the last frame drew, and its first cell.
    picture_rows: Vec<(u16, String)>, //AND EACH PICTURE ROW'S FIRST CELL
    /// How many times each avatar row was marked, alternating so a re-send is never a no-op.
    pub avatar_marks: Vec<(u16, usize)>, //HOW MANY TIMES EACH AVATAR ROW WAS MARKED

    //WRAP CACHE
    /// Bumped whenever entries need rewrapping.
    generation: u64,
    /// The wrap cache: width, generation, rows, picture placements, entry first rows, row tints.
    wrapped: Option<(u16, u64, Vec<Line<'static>>, Vec<Placement>, Vec<u16>, Vec<Option<Style>>)>,
    /// Parity of the striped entries trimmed off the top.
    stripe: bool, //PARITY OF THE MESSAGES TRIMMED OFF THE TOP
    /// Background of the striped entries.
    pub stripe_bg: Color,
    /// The terminal's background, as it reported it.
    terminal_bg: Option<(u8, u8, u8)>, //AS THE TERMINAL REPORTED IT
}

//IMPLEMENTATIONS
impl Selection
{
    /// Returns the two ends in reading order.
    pub fn ordered(&self) -> ((u16, u16), (u16, u16)) //THE TWO ENDS IN READING ORDER
    {
        if self.cursor < self.anchor { (self.cursor, self.anchor) } else { (self.anchor, self.cursor) }
    }
}

impl Default for App
{
    fn default() -> Self { Self::new() }
}

impl App
{
    /// Creates the initial state, with the connect box up.
    pub fn new() -> Self
    {
        Self
        {
            messages: VecDeque::new(),
            channel: String::new(),
            pm_return: None,
            unread_pms: HashMap::new(),
            unread_live_pms: HashMap::new(),
            private_unread_next: None,
            private_reads: HashMap::new(),
            panes: HashMap::new(),
            scroll: None,
            unread: 0,
            username: String::new(),
            role: Role::default(),
            color: None,
            online: Vec::new(),
            offline: BTreeMap::new(),
            offline_listed: false,
            banned: BTreeSet::new(),
            devices: HashMap::new(),
            channels: BTreeSet::new(),
            voice: Vec::new(),
            voice_roster: BTreeMap::new(),
            voice_activity: Vec::new(),
            voice_enabled: false,
            address: String::new(),
            server_name: String::new(),
            server_icon: None,
            icon: None,
            icon_of: None,
            icon_area: Rect::ZERO,
            icon_request: false,
            input: InputBuffer::new(),
            pane_inputs: HashMap::new(),
            command_history: Vec::new(),
            palette: Palette::new(),
            settings: Settings::new(),
            login: Some(Login::new()),
            tofu: None,
            account: None,
            theme: Theme::load(),
            overlays: Vec::new(),
            picture_rows: Vec::new(),
            avatar_marks: Vec::new(),
            picker: Picker::halfblocks(), //UNTIL init_picker HAS ASKED THE TERMINAL
            pane: Rect::ZERO,
            pane_offset: 0,
            selection: None,
            notice: None,
            playing: None,
            key_release: false,
            #[cfg(feature = "client_voice")]
            recording: None,
            typing_users: BTreeMap::new(),
            typing: false,
            typing_sent: None,
            list_requested: false,
            #[cfg(feature = "client_screen")]
            screens_requested: false,
            attachment_requests: Vec::new(),
            image_loads: Vec::new(),
            image_fetching: Vec::new(),
            history_anchor: None,
            history_cursor: None,
            history_pending: false,
            history_request: None,
            history_end: 0,
            private_cursor: None,
            private_request: None,
            leaving: false,
            logging_out: false,
            disconnect_reason: None,
            reconnect: Reconnect::default(),
            drop_stream: false,
            should_quit: false,
            exit_code: 0,
            quit_message: None,
            dirty: true,
            generation: 0,
            stripe: false,
            stripe_bg: theme::stripe(None),
            terminal_bg: None,
            wrapped: None,
        }
    }

    //BUILD THE PANEL FROM ROSTER + LOCAL SESSION
    /// Rebuilds the voice panel from the roster and the local session's activity.
    pub fn rebuild_voice(&mut self)
    {
        let mut users: Vec<VoiceUser> = Vec::with_capacity(self.voice_roster.len() + 1);

        //US, FROM THE LOCAL SESSION
        if self.voice_enabled
        {
            users.push(match self.voice_activity.iter().find(|user| user.is_local)
            {
                Some(local) => VoiceUser { username: self.username.clone(), ..*local },

                //THE FIRST TICK IS UP TO 100 ms AWAY
                None => VoiceUser
                {
                    id: 0,
                    username: self.username.clone(),
                    is_speaking: false,
                    latency: None,
                    is_local: true,
                },
            });
        }

        //EVERYBODY ELSE, IN ID ORDER
        for (id, (username, _)) in self.voice_roster.iter()
        {
            let heard = self.voice_activity.iter().find(|user| !user.is_local && user.id == *id);

            users.push(VoiceUser
            {
                id: *id,
                username: username.clone(),
                is_speaking: heard.is_some_and(|user| user.is_speaking),
                latency: heard.and_then(|user| user.latency),
                is_local: false,
            });
        }

        self.voice = users;
        self.dirty = true;
    }

    //OUTPUT
    /// Appends a styled line to the pane.
    pub fn push(&mut self, line: Line<'static>)
    {
        self.push_entry(Entry::Line(line));
    }

    //STORE A CHAT MESSAGE UNRENDERED
    /// Appends a chat message to the pane, clearing its author's typing notice.
    pub fn push_message(&mut self, username: String, id: usize, message_id: u64, timestamp: Option<u64>, text: String,
        colors: MessageColors, reply: Option<u64>)
    {
        self.push_entry(Entry::Message { username, id, message_id, timestamp, text, colors, reply, hearts: Vec::new(), edited: false, pinned: false });
    }

    //STORE AN ENTRY IN ANOTHER CHANNEL'S PARKED PANE
    /// Appends an entry to another channel's parked pane, creating it if needed.
    pub fn park_entry(&mut self, channel: String, entry: Entry)
    {
        let lobby = channel.is_empty();
        let pane = self.panes.entry(channel).or_default();

        pane.push_back(entry);

        while pane.len() > consts::HISTORY_LIMIT
        {
            pane.pop_front();

            //THE REPLAYED ENTRIES MOVE UP, OR GO
            if lobby
            {
                self.history_anchor = self.history_anchor.map(|anchor| anchor.saturating_sub(1));
                self.history_end = self.history_end.saturating_sub(1);

                if self.history_end == 0
                {
                    self.history_anchor = None;
                    self.history_cursor = None;
                }
            }
        }
    }

    //STORE A PRIVATE MESSAGE UNRENDERED
    /// Appends a private message to the pane.
    pub fn push_private(&mut self, username: String, sender_id: Option<usize>, message_id: u64, timestamp: Option<u64>, text: String, colors: MessageColors, reply: Option<u64>, persistent: bool)
    {
        let entry = Entry::Private { sent: sender_id.is_none(), username: username.clone(), sender_id, message_id, position: None, timestamp, text, colors, reply, hearts: Vec::new(), edited: false };
        let active = self.pm_username() == Some(username.as_str());
        if self.route_private(&username, entry) && sender_id.is_some()
        {
            self.track_private_unread(&username, message_id, active, persistent);
        }
    }

    /// Applies the server's unread summary independently of which history pages are loaded.
    pub fn restore_private_unread(&mut self, next: u64, senders: Vec<(String, u64, u64)>)
    {
        self.private_unread_next = Some(next);
        self.unread_pms = senders.into_iter().map(|(sender, count, newest)| (sender, (count, newest))).collect();
        self.dirty = true;
    }

    /// Returns the number of unread PMs from a sender.
    pub fn unread_private_count(&self, username: &str) -> Option<u64>
    {
        let count = self.unread_pms.get(username).map_or(0, |(count, _)| *count) +
            self.unread_live_pms.get(username).map_or(0, |(count, _)| *count);
        (count != 0).then_some(count)
    }

    fn track_private_unread(&mut self, username: &str, message_id: u64, active: bool, persistent: bool)
    {
        if persistent && self.private_unread_next.is_some_and(|next| message_id < next) { return; }

        #[cfg(feature = "client_voice")]
        if !active { sfx::play_private_message(); }

        if active && self.scroll.is_some() { self.unread += 1; }
        let unread = if persistent { &mut self.unread_pms } else { &mut self.unread_live_pms };
        let (count, newest) = unread.entry(username.to_owned()).or_default();
        *count += 1;
        *newest = (*newest).max(message_id);
        self.dirty = true;
    }

    fn queue_private_read(&mut self, peer: &str, message_id: u64)
    {
        if self.private_unread_next.is_none() { return; }
        let through = self.private_reads.entry(peer.to_owned()).or_default();
        *through = (*through).max(message_id);
    }

    /// Clears the badge after the newest unread message loads and the conversation is drawn at the bottom.
    pub fn mark_visible_private_read(&mut self)
    {
        if self.scroll.is_some() || self.login.is_some() || self.settings.open ||
            self.account.is_some() || self.tofu.is_some() || self.palette.is_visible() { return; }

        let Some(peer) = self.pm_username() else { return; };
        let newest = self.unread_pms.get(peer).into_iter().chain(self.unread_live_pms.get(peer))
            .map(|(_, newest)| *newest).max();
        let Some(newest) = newest else { return; };
        if !self.messages.iter().any(|entry| entry.message_id() == Some(newest)) { return; }

        let peer = peer.to_owned();
        self.unread_live_pms.remove(&peer);
        if let Some((_, newest)) = self.unread_pms.remove(&peer)
        {
            self.queue_private_read(&peer, newest);
        }
    }

    //THE NEWEST PAGE OF THE LOBBY'S HISTORY
    /// Merges the newest lobby page into the timeline.
    pub fn start_history(&mut self, entries: Vec<Entry>, start: u64, more: bool)
    {
        let channel = self.channel.clone();
        self.switch_pane(String::new());
        let room = self.merge_history(entries, false);
        self.history_cursor = (more && room).then_some(start);
        self.switch_pane(channel);
    }

    //AN OLDER LOBBY PAGE
    /// Merges an older lobby page without moving the view off what it was showing.
    pub fn prepend_history(&mut self, entries: Vec<Entry>, start: u64, more: bool)
    {
        self.history_pending = false;
        let channel = self.channel.clone();
        self.switch_pane(String::new());
        let room = self.merge_history(entries, true);
        self.history_cursor = (more && room).then_some(start);
        self.switch_pane(channel);
    }

    //THE NEWEST PAGE OF OUR PRIVATE HISTORY
    /// Routes the newest private page into conversations.
    pub fn start_private_history(&mut self, entries: Vec<(String, Entry)>, start: u64, more: bool)
    {
        for (peer, entry) in entries { self.route_private(&peer, entry); }
        self.private_cursor = more.then_some(start);
    }

    /// Routes an older page into conversations, preserving chronological order.
    pub fn prepend_private_history(&mut self, entries: Vec<(String, Entry)>, start: u64, more: bool)
    {
        self.history_pending = false;
        self.start_private_history(entries, start, more);
        //An older page can contain no messages for the open conversation.
        if more && self.pm_username().is_some() { self.dirty = true; }
    }

    /// The participant of the open private conversation.
    pub fn pm_username(&self) -> Option<&str> { self.channel.strip_prefix('\0') }

    /// Resolves the open PM pane's account id.
    pub fn pm_recipient(&self) -> Option<usize>
    {
        let username = self.pm_username()?;
        self.online.iter().find(|user| user.username == username).map(|user| user.id)
            .or_else(|| self.offline.iter().find(|(_, user)| user.0 == username).map(|(id, _)| *id))
    }

    /// Routes a live upload to the participant's conversation.
    pub fn push_private_media(&mut self, peer: &str, sender_id: Option<usize>, entry: Entry, persistent: bool)
    {
        let active = self.pm_username() == Some(peer);
        let incoming = entry.message_id().filter(|_| sender_id.is_some());
        if self.route_private(peer, entry) && let Some(message_id) = incoming
        {
            self.track_private_unread(peer, message_id, active, persistent);
        }
    }

    /// Opens a conversation without changing server channel membership.
    pub fn open_pm(&mut self, username: String)
    {
        if self.pm_username() == Some(username.as_str()) { return; }
        if self.pm_return.is_none() { self.pm_return = Some(self.channel.clone()); }
        self.switch_channel(format!("\0{username}"));
    }

    /// Returns to the channel that was visible before opening a PM.
    pub fn close_pm(&mut self)
    {
        if let Some(channel) = self.pm_return.take() { self.switch_channel(channel); }
    }

    fn route_private(&mut self, peer: &str, entry: Entry) -> bool
    {
        let channel = format!("\0{peer}");
        let active = self.channel == channel;
        let pane = if active { &mut self.messages } else { self.panes.entry(channel).or_default() };
        if pane.iter().any(|other| other.message_id() == entry.message_id()) { return false; }
        let timestamp = |entry: &Entry| match entry
        {
            Entry::Private { timestamp, message_id, .. } | Entry::Attachment { timestamp, message_id, .. } |
                Entry::Voice { timestamp, message_id, .. } => (timestamp.unwrap_or(0), *message_id),
            _ => (0, 0),
        };
        let key = timestamp(&entry);
        let index = pane.iter().position(|other| timestamp(other) > key).unwrap_or(pane.len());
        pane.insert(index, entry);
        while pane.len() > consts::HISTORY_LIMIT { pane.pop_front(); }
        if active { self.generation += 1; self.dirty = true; }
        true
    }

    //INSERT PUBLIC HISTORY INTO THE LOBBY TIMELINE
    /// Inserts replayed entries by their lobby position, preserving the view and selection.
    /// Returns whether the pane had room for the whole page.
    fn merge_history(&mut self, entries: Vec<Entry>, older: bool) -> bool
    {
        if self.history_anchor.is_none()
        {
            self.push_styled(t!("event.timeline"), theme::title());
            self.history_anchor = Some(self.messages.len());
            self.history_end = self.messages.len();
        }

        self.wrapped_rows();

        //REMEMBER THE ENTRY AND THE ROW WITHIN IT, NOT ITS OLD SCREEN POSITION
        let locate = |row: u16| self.wrapped.as_ref().and_then(|wrapped|
        {
            let index = wrapped.4.partition_point(|first| *first <= row).saturating_sub(1);
            Some((index, row.saturating_sub(*wrapped.4.get(index)?)))
        });

        let mut tracked =
        [
            self.scroll.and_then(locate),
            self.selection.as_ref().and_then(|selection| locate(selection.anchor.0)),
            self.selection.as_ref().and_then(|selection| locate(selection.cursor.0)),
        ];

        let room = consts::HISTORY_LIMIT.saturating_sub(self.messages.len());
        let skip = if older { entries.len().saturating_sub(room) } else { 0 };
        let anchor = self.history_anchor.unwrap();

        for entry in entries.into_iter().skip(skip)
        {
            let Some(position) = entry.history_position() else { continue };
            let index = anchor + self.messages.range(anchor..self.history_end)
                .take_while(|other| other.history_position().is_some_and(|key| key < position)).count();

            //A PAGE MAY HAVE BEEN REQUESTED AGAIN AFTER A CHANNEL SWITCH
            if self.messages.get(index).and_then(Entry::history_position) == Some(position) { continue; }

            self.messages.insert(index, entry);
            self.history_end += 1;

            for tracked in tracked.iter_mut().flatten()
            {
                if tracked.0 >= index { tracked.0 += 1; }
            }
        }

        //LOGIN PAGES KEEP THE NEWEST ENTRIES ACROSS BOTH STREAMS
        let trimmed = self.messages.len().saturating_sub(consts::HISTORY_LIMIT);
        for _ in 0..trimmed
        {
            self.messages.remove(anchor);
            self.history_end -= 1;

            for tracked in tracked.iter_mut().flatten()
            {
                if tracked.0 > anchor { tracked.0 -= 1; }
                else if tracked.0 == anchor { tracked.1 = 0; }
            }
        }

        self.generation += 1;
        self.dirty = true;
        self.wrapped_rows();

        let restore = |tracked: Option<(usize, u16)>| tracked.and_then(|(index, within)|
            self.wrapped.as_ref()?.4.get(index).map(|first| first.saturating_add(within)));

        if let Some(row) = restore(tracked[0]) { self.scroll = Some(row); }

        let selection_rows = (restore(tracked[1]), restore(tracked[2]));
        if let Some(selection) = self.selection.as_mut()
        {
            if let Some(row) = selection_rows.0 { selection.anchor.0 = row; }
            if let Some(row) = selection_rows.1 { selection.cursor.0 = row; }
        }

        skip == 0 && trimmed == 0
    }

    //DROP A DELETED MESSAGE FROM WHICHEVER PANE HOLDS IT
    /// Removes a deleted message from whichever pane holds it.
    pub fn delete_message(&mut self, message_id: u64)
    {
        let lobby = self.channel.is_empty();

        if let Some(index) = self.messages.iter().position(|entry| entry.message_id() == Some(message_id))
        {
            self.remove_entry(index, lobby);
        }
        //PRIVATE MESSAGES MAY ALSO BE PARKED IN ANOTHER CHANNEL
        else if let Some((channel, index)) = self.panes.iter().find_map(|(channel, pane)|
            Some((channel.clone(), pane.iter().position(|entry| entry.message_id() == Some(message_id))?)))
        {
            self.panes.get_mut(&channel).unwrap().remove(index);
            if channel.is_empty() { self.shift_anchor(index); }
        }
    }

    //WHO HEARTED A LOADED MESSAGE
    /// Returns who hearted a message, if it is loaded.
    pub fn hearts_of(&self, message_id: u64) -> Option<Vec<String>>
    {
        self.messages.iter().chain(self.panes.values().flatten())
            .find(|entry| entry.message_id() == Some(message_id))
            .map(|entry| entry.hearts().to_vec())
    }

    //A MESSAGE'S HEARTS CHANGED
    /// Updates a message's hearts.
    pub fn set_hearts(&mut self, message_id: u64, hearts: Vec<String>)
    {
        self.update_message(message_id, |entry| entry.set_hearts(hearts));
    }

    //A MESSAGE WAS PINNED OR UNPINNED
    /// Updates a message's pin.
    pub fn set_pinned(&mut self, message_id: u64, pinned: bool)
    {
        self.update_message(message_id, |entry| entry.set_pinned(pinned));
    }

    //A MESSAGE WAS REWORDED
    /// Rewords a message.
    pub fn edit_message(&mut self, message_id: u64, text: String)
    {
        self.update_message(message_id, |entry| entry.set_text(text));
    }

    //CHANGE A MESSAGE IN PLACE, WHICHEVER PANE HOLDS IT
    /// Changes a message in place in whichever pane holds it, keeping the scroll and selection on
    /// the same text.
    fn update_message(&mut self, message_id: u64, change: impl FnOnce(&mut Entry))
    {
        let Some(index) = self.messages.iter().position(|entry| entry.message_id() == Some(message_id)) else
        {
            //A PARKED PANE ONLY UPDATES THE ENTRY
            if let Some(entry) = self.panes.values_mut().flatten().find(|entry| entry.message_id() == Some(message_id))
            {
                change(entry);
            }

            return;
        };

        self.rewrap(self.pane.width);

        let before = self.wrapped_len();
        let end = self.wrapped.as_ref().and_then(|wrapped| wrapped.4.get(index + 1).copied()).unwrap_or(before);

        change(&mut self.messages[index]);

        self.generation += 1;
        self.dirty = true;

        let delta = self.wrapped_rows() as i32 - before as i32;

        //ROWS BELOW IT MOVE WITH IT
        let shift = |row: u16| match row >= end
        {
            true => (row as i32 + delta).max(0) as u16,
            false => row,
        };

        if let Some(scroll) = self.scroll.as_mut() { *scroll = shift(*scroll); }

        if let Some(selection) = self.selection.as_mut()
        {
            selection.anchor.0 = shift(selection.anchor.0);
            selection.cursor.0 = shift(selection.cursor.0);
        }
    }

    //REMOVE AN ENTRY OF THE PANE BEING LOOKED AT
    /// Removes an entry from the pane being read, moving the scroll, selection and history anchor up
    /// by the rows it took.
    fn remove_entry(&mut self, index: usize, lobby: bool)
    {
        self.rewrap(self.pane.width);

        let first = self.wrapped.as_ref().and_then(|wrapped| wrapped.4.get(index).copied()).unwrap_or(0);
        let before = self.wrapped_len();

        self.messages.remove(index);
        if lobby { self.shift_anchor(index); }

        self.generation += 1;
        self.dirty = true;

        let removed = before.saturating_sub(self.wrapped_rows());

        //ROWS BELOW IT MOVE UP, ROWS INSIDE IT LAND ON ITS START
        let shift = |row: u16| match row
        {
            row if row >= first + removed => row - removed,
            row if row > first => first,
            row => row,
        };

        if let Some(scroll) = self.scroll.as_mut() { *scroll = shift(*scroll); }

        if let Some(selection) = self.selection.as_mut()
        {
            selection.anchor.0 = shift(selection.anchor.0);
            selection.cursor.0 = shift(selection.cursor.0);
        }
    }

    /// Moves the history anchor up when an entry above it goes.
    fn shift_anchor(&mut self, index: usize) //THE REPLAYED ENTRIES MOVE UP WITH IT
    {
        if let Some(anchor) = self.history_anchor.as_mut() && index < *anchor { *anchor -= 1; }
        if index < self.history_end { self.history_end -= 1; }
    }

    //ROWS THE PANE WRAPS TO AT ITS LAST WIDTH
    /// Returns the rows the pane wraps to at its last width.
    fn wrapped_rows(&mut self) -> u16
    {
        self.rewrap(self.pane.width);
        self.wrapped_len()
    }

    //THE QUEUED FETCHES STILL WORTH MAKING, A FEW AT A TIME
    /// Returns the queued fetches still worth making, up to
    /// [`MAX_IMAGE_FETCHES`](consts::MAX_IMAGE_FETCHES) in flight.
    ///
    /// A request whose caption has left reach is dropped and its caption goes back to
    /// [`Picture::Deferred`].
    pub fn take_attachment_requests(&mut self) -> Vec<[u8; 32]>
    {
        if self.attachment_requests.is_empty() { return Vec::new(); }

        let drawn = self.pane.height > 0;
        let visible = match drawn
        {
            true => self.on_screen(),
            false => Vec::new(),
        };

        let mut send = Vec::new();
        let mut queued = Vec::new();

        for hash in mem::take(&mut self.attachment_requests)
        {
            let waiting: Vec<usize> = self.messages.iter().enumerate()
                .filter(|(_, entry)| matches!(entry, Entry::Attachment { hash: Some(h), picture: Picture::Waiting, .. } if *h == hash))
                .map(|(entry, _)| entry)
                .collect();

            //SCROLLED AWAY BEFORE ITS TURN
            if drawn && !waiting.is_empty() && !waiting.iter().any(|entry| visible.contains(entry))
            {
                for entry in waiting
                {
                    if let Some(Entry::Attachment { picture, .. }) = self.messages.get_mut(entry) { *picture = Picture::Deferred; }
                }

                continue;
            }

            match self.image_fetching.len() < consts::MAX_IMAGE_FETCHES
            {
                true =>
                {
                    self.image_fetching.push(hash);
                    send.push(hash);
                },

                false => queued.push(hash),
            }
        }

        self.attachment_requests = queued;

        send
    }

    //A FETCH CAME BACK
    /// Frees the fetch slot of an answered request.
    pub fn fetched(&mut self, hash: &[u8; 32])
    {
        if let Some(index) = self.image_fetching.iter().position(|h| h == hash) { self.image_fetching.swap_remove(index); }
    }

    //ENTRIES WHOSE CAPTION IS WITHIN REACH
    /// Returns the entries whose caption is within reach.
    fn on_screen(&mut self) -> Vec<usize>
    {
        let (offset, height) = (self.pane_offset, self.pane.height);

        self.placements(self.pane.width).into_iter()
            .filter(|placement| in_reach(placement, offset, height))
            .map(|placement| placement.entry)
            .collect()
    }

    //A PICTURE THAT CAME WITH ITS BYTES
    /// Appends a decoded picture to the pane.
    pub fn push_image(&mut self, username: String, filename: String, message_id: u64, timestamp: Option<u64>,
        hash: [u8; 32], image: Animation, username_color: Option<u8>)
    {
        let picture = self.fit(image);

        self.push_entry(Entry::Attachment { username, filename, message_id, timestamp, username_color, hash: Some(hash), picture, hearts: Vec::new(), pinned: false });
    }

    //A TRANSFER STARTING
    /// Appends a transfer to the pane.
    pub fn push_transfer(&mut self, uid: u64, filename: String, total: u64, upload: bool)
    {
        self.push_entry(Entry::Transfer(Transfer { uid, upload, filename, done: 0, total, outcome: None }));
    }

    //MOVE A TRANSFER'S BAR ALONG
    /// Moves a transfer's progress along.
    pub fn update_transfer(&mut self, uid: u64, done: u64)
    {
        let Some(transfer) = self.transfer(uid) else { return };

        let before = percent(transfer.done, transfer.total);

        transfer.done = done;

        //THE ROW ONLY CHANGES WITH THE PERCENTAGE
        if percent(done, transfer.total) == before { return; }

        self.generation += 1;
        self.dirty = true;
    }

    //A TRANSFER THAT ENDED, WELL OR NOT
    /// Marks a transfer finished.
    pub fn finish_transfer(&mut self, uid: u64, ok: bool)
    {
        let Some(transfer) = self.transfer(uid) else { return };

        transfer.done = transfer.total;
        transfer.outcome = Some(ok);

        self.generation += 1;
        self.dirty = true;
    }

    //THE NEWEST ROW THAT TICK NAMES
    /// Returns the newest transfer with this id.
    fn transfer(&mut self, uid: u64) -> Option<&mut Transfer>
    {
        self.messages.iter_mut().rev().find_map(|entry| match entry
        {
            Entry::Transfer(transfer) if transfer.uid == uid => Some(transfer),
            _ => None,
        })
    }

    //A CAPTION WITHOUT ITS PICTURE
    /// Appends a picture's caption without the picture.
    pub fn push_caption(&mut self, username: String, filename: String, message_id: u64, timestamp: Option<u64>,
        hash: [u8; 32], picture: Picture, username_color: Option<u8>)
    {
        self.push_entry(Entry::Attachment { username, filename, message_id, timestamp, username_color, hash: Some(hash), picture, hearts: Vec::new(), pinned: false });
    }

    //A VOICE MESSAGE, HERE OR IN ITS OWN CHANNEL'S PANE
    /// Appends a voice message to the pane, or to its channel's parked pane.
    pub fn push_voice(&mut self, channel: Option<String>, username: String, message_id: u64, timestamp: Option<u64>,
        voice: VoiceNote, username_color: Option<u8>)
    {
        let entry = Entry::Voice { username, message_id, timestamp, username_color, voice, playback: Playback::Idle, hearts: Vec::new(), pinned: false };

        match channel
        {
            Some(channel) if channel != self.channel => self.park_entry(channel, entry),
            _ => self.push_entry(entry),
        }
    }

    //THE HASH AND SOURCE OF A LOADED PLAYABLE MESSAGE
    /// Returns the content hash with its voice or attachment source.
    ///
    /// # Returns
    /// `Err` with a message for the user if it is not in the pane or the parked lobby.
    pub fn playable_of(&self, message_id: u64) -> Result<PlaybackSource, String>
    {
        let entry = self.messages.iter().chain(self.panes.get("").into_iter().flatten())
            .find(|entry| entry.message_id() == Some(message_id))
            .ok_or_else(|| t!("media.not_loaded", message_id))?;

        match entry
        {
            Entry::Voice { voice, .. } => Ok(PlaybackSource::Voice(voice.hash)),
            Entry::Attachment { hash: Some(hash), .. } => Ok(PlaybackSource::Attachment(*hash)),
            _ => Err(t!("media.unsupported").to_owned()),
        }
    }

    //WHICH VOICE MESSAGE IS UNDER THE POINTER
    /// Returns the voice message entry under a pane cell.
    pub fn voice_at(&mut self, column: u16, row: u16) -> Option<usize>
    {
        let pane = self.pane;

        if column < pane.x || column >= pane.x + pane.width { return None; }
        if row < pane.y || row >= pane.y + pane.height { return None; }

        let (row, _) = self.pane_cell(column, row);

        self.rewrap(pane.width);

        let starts = &self.wrapped.as_ref()?.4;
        let entry = starts.partition_point(|start| *start <= row).checked_sub(1)?;

        matches!(self.messages.get(entry), Some(Entry::Voice { .. })).then_some(entry)
    }

    //CLIP OF A VOICE ENTRY, AND IF IT PLAYS
    /// Returns a voice entry's clip and whether it is playing.
    pub fn voice_entry(&self, entry: usize) -> Option<([u8; 32], bool)>
    {
        match self.messages.get(entry)?
        {
            Entry::Voice { voice, playback, .. } => Some((voice.hash, matches!(playback, Playback::Playing(_) | Playback::Loading))),
            _ => None,
        }
    }

    //SET EVERY ENTRY OF ONE CLIP
    /// Sets the playback state of every entry of one clip, in every pane.
    pub fn set_playback(&mut self, hash: &[u8; 32], playback: Playback)
    {
        let mut changed = false;

        //PARKED PANES TOO
        for entry in self.messages.iter_mut().chain(self.panes.values_mut().flatten())
        {
            if let Entry::Voice { voice, playback: slot, .. } = entry && voice.hash == *hash && *slot != playback
            {
                *slot = playback;
                changed = true;
            }
        }

        if changed
        {
            self.generation += 1;
            self.dirty = true;
        }
    }

    //A PLAY THAT NEVER STARTED
    /// Clears the loading state of a play that never started.
    pub fn stop_loading(&mut self)
    {
        let loading: Vec<[u8; 32]> = self.messages.iter().filter_map(|entry| match entry
        {
            Entry::Voice { voice, playback: Playback::Loading, .. } => Some(voice.hash),
            _ => None,
        }).collect();

        for hash in loading { self.set_playback(&hash, Playback::Idle); }
    }

    //FOLLOW WHAT THE PLAYER IS DOING
    /// Follows the player, bumping the generation only when the shown second changes.
    pub fn sync_playing(&mut self, now: Option<(Option<u64>, [u8; 32], u32)>)
    {
        let now = now.map(|(message_id, hash, ms)| (message_id, hash, ms / 1000));

        if now == self.playing { return; }

        //RESET THE ONE THAT STOPPED
        if let Some((None, hash, _)) = self.playing.filter(|(source, hash, _)|
            now.is_none_or(|(playing_source, playing, _)| playing_source != *source || playing != *hash))
        {
            self.set_playback(&hash, Playback::Idle);
        }

        if let Some((None, hash, seconds)) = now { self.set_playback(&hash, Playback::Playing(seconds)); }

        self.playing = now;
        self.generation += 1;
        self.dirty = true;
    }

    //REPLACE ONE VIDEO FRAME THROUGH THE EXISTING IMAGE RENDERER
    #[cfg(feature = "client_voice")]
    pub fn deliver_media_frame(&mut self, message_id: u64, frame: ImageFrame)
    {
        let entry = self.messages.iter().position(|entry|
            matches!(entry, Entry::Attachment { message_id: stored, .. } if *stored == message_id));
        let Some(entry) = entry else { return };
        let picture = self.fit(vec![frame]);

        if let Some(Entry::Attachment { picture: slot, .. }) = self.messages.get_mut(entry) { *slot = picture; }

        self.generation += 1;
        self.dirty = true;
    }

    //A CLICKED CAPTION
    /// Handles a click on a caption: marks it waiting and returns the hash to fetch.
    pub fn request_image(&mut self, entry: usize) -> Option<[u8; 32]>
    {
        let Some(Entry::Attachment { hash, picture, .. }) = self.messages.get_mut(entry) else { return None };

        if !matches!(picture, Picture::Absent | Picture::Gone) { return None; }

        *picture = Picture::Waiting;

        self.generation += 1;
        self.dirty = true;

        *hash
    }

    //FILL THE OLDEST LINE STILL WAITING
    /// Fills the waiting or offered captions of a picture; `None` marks waiting ones unavailable.
    ///
    /// A deferred caption is not filled: it has not asked yet.
    pub fn deliver_image(&mut self, hash: [u8; 32], image: Option<Animation>)
    {
        let (picture, asked) = match image
        {
            Some(image) => (self.fit(image), false),
            None => (Picture::Gone, true),
        };

        let waiting = self.messages.iter().position(|entry| match entry
        {
            Entry::Attachment { hash: Some(h), picture: slot, .. } if *h == hash => match asked
            {
                true => matches!(slot, Picture::Waiting),
                false => matches!(slot, Picture::Absent | Picture::Waiting),
            },

            _ => false,
        });

        let Some(entry) = waiting else { return };

        if let Some(Entry::Attachment { picture: slot, .. }) = self.messages.get_mut(entry) { *slot = picture; }

        self.generation += 1;
        self.dirty = true;
    }

    //CUT EVERY FRAME DOWN TO IMAGE_ROWS
    /// Fits a picture to [`IMAGE_ROWS`](consts::IMAGE_ROWS).
    fn fit(&self, image: Animation) -> Picture
    {
        Picture::Ready(self.fit_rows(image, consts::IMAGE_ROWS))
    }

    //THE SAME, TO WHATEVER ROW BUDGET THE PICTURE IS DRAWN UNDER
    /// Fits a picture to a row budget, reserving its rows without building a protocol.
    fn fit_rows(&self, image: Animation, rows: u16) -> Box<Fitted>
    {
        let font = self.picker.font_size();
        let limit = rows as u32 * font.height as u32;

        //EVERY FRAME IS HELD AT ONCE
        let frames = image.into_iter().map(|ImageFrame { image, delay }|
        {
            let image = match image.height() > limit
            {
                true => image.resize(image.width(), limit, FilterType::Triangle),
                false => image,
            };

            ImageFrame { image, delay }
        }).collect::<Animation>();

        let next = Instant::now() + frames.first().map(|frame| frame.delay).unwrap_or_default();

        Box::new(Fitted
        {
            frames,
            current: 0,
            next,
            rows: 1,
            fitted: 0,
            protocol: None,
            unloaded: None,
        })
    }

    //THE PROFILE PICTURE THE BOX ASKED FOR
    /// Takes the profile picture the profile box asked for.
    pub fn deliver_avatar(&mut self, hash: [u8; 32], image: Option<Animation>)
    {
        let Some(image) = image else { return };

        self.settings.picture = Some(self.fit_rows(image, consts::AVATAR_ROWS));
        self.settings.picture_of = Some(hash);
        self.dirty = true;
    }

    //WHETHER A PICTURE THAT CAME BACK IS THE ONE THE PROFILE BOX IS WAITING FOR
    /// Returns whether the profile box is waiting for this picture.
    pub fn wants_avatar(&self, hash: &[u8; 32]) -> bool
    {
        self.settings.open && self.settings.avatar.as_ref() == Some(hash)
            && self.settings.picture_of.as_ref() != Some(hash)
    }

    //BUILD THE PROFILE PICTURE AT THE SIZE THE BOX RESERVED FOR IT
    /// Builds the profile picture at the size the box reserved.
    pub fn load_avatar(&mut self, width: u16)
    {
        if let Some(ready) = self.settings.picture.as_mut() { load_fitted(&self.picker, ready, width, consts::AVATAR_ROWS); }
    }

    //AND STEP IT, WHICH THE PANE'S CLOCK DOES NOT REACH
    /// Steps an animated profile picture.
    fn advance_avatar(&mut self)
    {
        if !self.settings.open { return; }

        let font = self.picker.font_size();

        if let Some(ready) = self.settings.picture.as_mut() && step_fitted(ready, consts::AVATAR_ROWS, font)
        {
            self.dirty = true;
        }
    }

    //THE SERVER'S PICTURE, NAMED OR DROPPED
    /// Sets or drops the server icon, queueing its load.
    pub fn set_server_icon(&mut self, hash: Option<[u8; 32]>)
    {
        self.server_icon = hash;

        if self.icon_of != hash
        {
            self.icon = None;
            self.icon_of = None;

            //FETCHED LIKE A CAPTION'S
            if let Some(hash) = hash { self.image_loads.push(hash); }
        }

        self.dirty = true;
    }

    //WHETHER A PICTURE THAT CAME BACK IS THE SERVER'S
    /// Returns whether this picture is the server icon.
    pub fn wants_icon(&self, hash: &[u8; 32]) -> bool
    {
        self.server_icon.as_ref() == Some(hash) && self.icon_of.as_ref() != Some(hash)
    }

    /// Takes the decoded server icon.
    pub fn deliver_icon(&mut self, hash: [u8; 32], image: Option<Animation>)
    {
        let Some(image) = image else { return };

        self.icon = Some(self.fit_rows(image, consts::ICON_ROWS));
        self.icon_of = Some(hash);
        self.dirty = true;
    }

    //BUILD THE SERVER'S PICTURE AT THE SIZE THE SIDEBAR RESERVED FOR IT
    /// Builds the server icon at the size the sidebar reserved.
    pub fn load_icon(&mut self)
    {
        let width = self.icon_area.width;

        if width == 0 { return; }

        if let Some(ready) = self.icon.as_mut() { load_fitted(&self.picker, ready, width, consts::ICON_ROWS); }
    }

    //AND STEP IT WHILE IT IS ON SCREEN
    /// Steps an animated server icon while it is on screen.
    fn advance_icon(&mut self)
    {
        if self.icon_area.width == 0 { return; }

        let font = self.picker.font_size();

        if let Some(ready) = self.icon.as_mut() && step_fitted(ready, consts::ICON_ROWS, font)
        {
            self.dirty = true;
        }
    }

    //STEP EVERY ANIMATION THAT IS DUE
    /// Steps every on-screen animation that is due, skipping frames that came due late.
    pub fn advance_animations(&mut self)
    {
        self.advance_avatar();
        self.advance_icon();

        let pane = self.pane;

        if pane.width == 0 || pane.height == 0 { return; }

        let now = Instant::now();
        let offset = self.pane_offset;
        let font = self.picker.font_size();

        //ONLY THE PICTURES ON SCREEN
        let visible = self.placements(pane.width).into_iter()
            .filter(|placement| placement.height > 0
                && placement.row < offset + pane.height
                && placement.row + placement.height > offset)
            .map(|placement| placement.entry)
            .collect::<Vec<usize>>();

        for entry in visible
        {
            let Some(Entry::Attachment { picture: Picture::Ready(ready), .. }) = self.messages.get_mut(entry)
                else { continue };

            //A STILL NEVER ADVANCES
            if ready.frames.len() < 2 || ready.protocol.is_none() || now < ready.next { continue; }

            //TOO FAR BEHIND TO CATCH UP
            if now.duration_since(ready.next) > consts::ANIMATION_CATCHUP { ready.next = now; }

            while now >= ready.next
            {
                ready.current = (ready.current + 1) % ready.frames.len();
                ready.next += ready.frames[ready.current].delay;
            }

            let image = fit_image(&ready.frames[ready.current].image, ready.fitted, consts::IMAGE_ROWS, font);

            //REUSE THE PROTOCOL TYPE TO KEEP THE IMAGE ID
            ready.protocol = ready.protocol.take().map(|protocol|
            {
                let background = protocol.background_color();

                StatefulProtocol::new(image, font, background, protocol.protocol_type_owned())
            });

            self.dirty = true;
        }
    }

    //BUILD THE PICTURES WITHIN REACH AND PUT THE REST DOWN
    /// Loads what is within reach of the view and unloads what is not: builds pictures, queues their
    /// loads, and asks for an older history page when the top comes near.
    ///
    /// Called with the geometry the pane was just drawn with.
    pub fn load_visible(&mut self, width: u16, offset: u16, height: u16)
    {
        let font = self.picker.font_size();

        //EACH STREAM NEEDS AN OLDER PAGE AS ITS FIRST ENTRY COMES WITHIN REACH
        if self.pm_username().is_some() && !self.history_pending && offset < height
        {
            if let Some(cursor) = self.private_cursor
            {
                self.history_pending = true;
                self.private_request = Some(cursor);
            }
        }
        if self.channel.is_empty() && !self.history_pending
        {
            let first_row = |private: bool| self.messages.iter().enumerate().find_map(|(index, entry)|
            {
                let (_, lobby, _) = entry.history_position()?;
                if lobby == private { return None; }
                self.wrapped.as_ref()?.4.get(index).copied()
            }).or_else(|| self.wrapped.as_ref()?.4.get(self.history_anchor?).copied());

            let lobby = self.history_cursor.and_then(|cursor| Some((first_row(false)?, cursor)));
            let private: Option<(u16, u64)> = None;
            let near = |row: u16| offset < row.saturating_add(height.saturating_mul(consts::PRELOAD_SCREENS + 1));

            //FILL THE STREAM WHOSE OLDEST LOADED MESSAGE IS NEWER FIRST
            if let Some((row, cursor)) = private && near(row) && lobby.is_none_or(|(other, _)| row >= other)
            {
                self.history_pending = true;
                self.private_request = Some(cursor);
            } else if let Some((row, cursor)) = lobby && near(row)
            {
                self.history_pending = true;
                self.history_request = Some(cursor);
            } else if let Some((row, cursor)) = private && near(row)
            {
                self.history_pending = true;
                self.private_request = Some(cursor);
            }
        }

        for placement in self.placements(width)
        {
            let visible = in_reach(&placement, offset, height);

            let Some(Entry::Attachment { hash, picture, .. }) = self.messages.get_mut(placement.entry)
                else { continue };

            match picture
            {
                //OUT OF THE CACHE, NOW THAT IT IS NEARLY IN VIEW
                Picture::Deferred if visible =>
                {
                    if let Some(hash) = *hash { self.image_loads.push(hash); }

                    *picture = Picture::Waiting;
                },

                Picture::Ready(ready) => match visible
                {
                    true => if ready.fitted != width || ready.protocol.is_none()
                    {
                        let image = fit_image(&ready.frames[ready.current].image, width, consts::IMAGE_ROWS, font);

                        //REUSE THE PROTOCOL TYPE TO KEEP THE IMAGE ID
                        ready.protocol = Some(match ready.unloaded.take()
                        {
                            Some(Unloaded { kind, background }) =>
                                StatefulProtocol::new(image, font, background, kind),

                            None => self.picker.new_resize_protocol(image),
                        });

                        ready.fitted = width;
                    },

                    //OFF SCREEN KEEPS ONLY THE FRAMES
                    false => if let Some(protocol) = ready.protocol.take()
                    {
                        ready.unloaded = Some(Unloaded
                        {
                            background: protocol.background_color(),
                            kind: protocol.protocol_type_owned(),
                        });
                    },
                },

                _ => {},
            }
        }
    }

    //THE QUERY WANTS STDIO TO ITSELF
    /// Queries the terminal's graphics support, cell size and background.
    pub fn init_picker(&mut self)
    {
        let options = QueryStdioOptions { terminal_background_color_osc: true, ..Default::default() };

        let Ok(picker) = Picker::from_query_stdio_with_options(options) else { return };

        //THE STRIPE FOLLOWS THE TERMINAL'S BACKGROUND
        let background = picker.capabilities().iter().find_map(|capability| match capability
        {
            Capability::Background(r, g, b) => Some((*r, *g, *b)),
            _ => None,
        });

        self.terminal_bg = background;
        self.stripe_bg = theme::stripe(background);
        self.picker = picker;
        self.generation += 1;
    }

    /// Appends an entry, trimming the pane to [`HISTORY_LIMIT`](consts::HISTORY_LIMIT).
    fn push_entry(&mut self, entry: Entry)
    {
        self.messages.push_back(entry);

        while self.messages.len() > consts::HISTORY_LIMIT
        {
            if self.messages.pop_front().is_some_and(|entry| entry.striped()) { self.stripe = !self.stripe; }

            //THE REPLAYED ENTRIES MOVE UP, OR GO
            if self.channel.is_empty()
            {
                self.history_anchor = self.history_anchor.map(|anchor| anchor.saturating_sub(1));
                self.history_end = self.history_end.saturating_sub(1);

                if self.history_end == 0
                {
                    self.history_anchor = None;
                    self.history_cursor = None;
                }
            }
        }

        self.generation += 1;
        self.dirty = true;

        if self.scroll.is_some() { self.unread += 1; }
    }

    /// Appends unstyled text.
    pub fn push_text(&mut self, text: impl Into<String>)
    {
        self.push(Line::from(Span::raw(text.into())));
    }

    /// Appends styled text.
    pub fn push_styled(&mut self, text: impl Into<String>, style: Style)
    {
        self.push(Line::from(Span::styled(text.into(), style)));
    }

    //CLEAR THE PANE BEING LOOKED AT
    /// Clears the pane being read.
    pub fn clear_messages(&mut self)
    {
        self.messages.clear();
        self.wrapped = None;
        self.selection = None;
        self.scroll = None;
        self.unread = 0;

        //NOTHING LEFT TO PAGE ABOVE
        if self.channel.is_empty()
        {
            self.history_anchor = None;
            self.history_cursor = None;
            self.history_end = 0;
        }

        self.generation += 1;
        self.dirty = true;
    }

    //PARK THE OLD PANE, PUT BACK THE NEW ONE
    /// Switches views, restoring the destination's input and messages.
    pub fn switch_channel(&mut self, channel: String)
    {
        if channel == self.channel { return; }

        let input = self.pane_inputs.remove(&channel)
            .unwrap_or_else(|| InputBuffer::with_history(self.command_history.clone()));
        self.pane_inputs.insert(self.channel.clone(), mem::replace(&mut self.input, input));
        self.palette.dismiss();
        self.typing = false;
        self.typing_sent = None;
        self.switch_pane(channel);
    }

    /// Records a command in every view's recall history.
    pub fn push_command_history(&mut self, input: &str)
    {
        self.input.push_history(input);
        for buffer in self.pane_inputs.values_mut() { buffer.append_history(input); }
        if self.command_history.last().map(String::as_str) != Some(input)
        {
            self.command_history.push(input.to_owned());
        }
    }

    /// Switches message panes, including when handling lobby history in the background.
    fn switch_pane(&mut self, channel: String)
    {
        if channel == self.channel { return; }

        let mut parked = mem::take(&mut self.messages);

        //AN ANSWER WOULD LAND IN THE WRONG PANE
        for entry in parked.iter_mut()
        {
            if let Entry::Attachment { picture: picture @ Picture::Waiting, .. } = entry { *picture = Picture::Deferred; }
        }

        if !parked.is_empty() { self.panes.insert(mem::take(&mut self.channel), parked); }

        self.messages = self.panes.remove(&channel).unwrap_or_default();
        self.channel = channel;

        self.typing_users.clear();

        self.wrapped = None;
        self.selection = None;
        self.scroll = None;
        self.unread = 0;

        self.generation += 1;
        self.dirty = true;
    }

    /// Moves live account state to the new username.
    pub fn rename_account(&mut self, old_username: &str, username: &str)
    {
        if old_username == username { return; }

        //REFRESH TYPING AND VOICE LABELS
        self.stopped_typing(old_username);

        for (name, _) in self.voice_roster.values_mut()
        {
            if name == old_username { *name = username.to_owned(); }
        }

        self.rebuild_voice();

        //MOVE PRIVATE UNREAD AND READ POSITIONS
        for unread in [&mut self.unread_pms, &mut self.unread_live_pms]
        {
            if let Some(count) = unread.remove(old_username) { unread.insert(username.to_owned(), count); }
        }

        if let Some(through) = self.private_reads.remove(old_username)
        {
            self.private_reads.insert(username.to_owned(), through);
        }

        //MOVE PRIVATE SCROLLBACK AND DRAFTS
        let old_pane = format!("\0{old_username}");
        let new_pane = format!("\0{username}");

        if self.channel == old_pane { self.channel = new_pane.clone(); }

        if let Some(pane) = self.panes.remove(&old_pane)
        {
            self.panes.insert(new_pane.clone(), pane);
        }

        if let Some(input) = self.pane_inputs.remove(&old_pane)
        {
            self.pane_inputs.insert(new_pane, input);
        }

        self.dirty = true;
    }

    //HIGHEST ROLE FIRST, THEN BY ID
    /// Sorts the roster: highest role first, then by id.
    pub fn sort_online(&mut self)
    {
        self.online.sort_by_key(|user| (Reverse(user.role), user.id));
    }

    //THE ROSTER SPLIT BY ROLE
    /// Returns the roster split by role.
    pub fn online_sections(&self) -> impl Iterator<Item = &[OnlineUser]>
    {
        self.online.chunk_by(|a, b| a.role == b.role)
    }

    //DROP THE SCROLLBACK OF AN EMPTY CHANNEL
    /// Drops the parked panes of channels that no longer exist.
    pub fn prune_panes(&mut self)
    {
        self.panes.retain(|channel, _| channel.is_empty() || channel.starts_with('\0') || self.channels.contains(channel));
    }

    //RE-READ THE STYLING AND REPAINT THE HISTORY
    /// Rereads the config-driven styling and rewraps everything.
    pub fn reload_theme(&mut self)
    {
        self.theme.reload();
        self.stripe_bg = theme::stripe(self.terminal_bg);

        //THE WRAP CACHE HOLDS RENDERED LINES
        self.generation += 1;
        self.wrapped = None;
        self.dirty = true;
    }

    //PUT A REPLAYED ANSWER IN THE FIELD FOR THE TICK TO SEND
    /// Puts a remembered login answer in the field for the tick to send, during a reconnect.
    pub fn answer_step(&mut self, stage: Stage)
    {
        let Some(answer) = self.reconnect.answer(stage) else { return };

        if let Some(login) = self.login.as_mut() { login.input.insert_str(&answer); }

        self.reconnect.submit = true;
    }

    //THROW THE SESSION AWAY, BRING BACK THE BOX
    /// Ends the session: brings back the connect box with the reason, clears every session view and
    /// arms the reconnect when the drop was not asked for.
    pub fn disconnected(&mut self, reason: impl Into<String>)
    {
        //CARRY THE DIAL COUNTER OVER
        let attempt = self.login.as_ref().map_or(0, Login::attempt);
        //A LOGOUT IS NOT A NET FAIL - IT ASKED FOR THIS
        if self.logging_out { self.reconnect.forget(); }

        //DIAL BACK UNLESS WE HAVE RUN OUT OF TRIES - THE REASON IS WHAT IS LEFT ON SCREEN IF WE HAVE
        let retrying = self.reconnect.arm();

        self.login = Some(Login::again(&self.address, attempt, reason.into()));
        self.drop_stream = true; //THE WRITE HALF BELONGS TO THE EVENT LOOP

        //A NEW SESSION STARTS BLANK
        self.clear_messages();
        self.panes.clear();
        self.channel.clear();
        self.pm_return = None;
        self.unread_pms.clear();
        self.unread_live_pms.clear();
        self.private_unread_next = None;
        self.private_reads.clear();

        self.input = InputBuffer::new();
        self.pane_inputs.clear();
        self.command_history.clear();
        self.palette.dismiss();
        self.settings.close();
        self.tofu = None;
        self.account = None;

        self.username.clear();
        self.role = Role::default(); //THE NEXT SERVER GRANTS ITS OWN
        self.color = None;
        self.server_name.clear();
        self.server_icon = None;
        self.icon = None;
        self.icon_of = None;
        self.icon_area = Rect::ZERO;
        self.icon_request = false;
        self.online.clear();
        self.offline.clear();
        self.offline_listed = false;
        self.banned.clear();
        self.devices.clear();
        self.channels.clear();
        self.voice.clear();
        self.voice_roster.clear();
        self.voice_activity.clear();
        self.voice_enabled = false;

        self.typing_users.clear();
        self.typing = false;
        self.typing_sent = None;

        self.playing = None;
        #[cfg(feature = "client_voice")]
        { self.recording = None; }

        self.list_requested = false;
        #[cfg(feature = "client_screen")]
        { self.screens_requested = false; }
        self.attachment_requests.clear();
        self.image_loads.clear();
        self.image_fetching.clear();
        self.history_anchor = None;
        self.history_cursor = None;
        self.history_pending = false;
        self.history_request = None;
        self.history_end = 0;
        self.private_cursor = None;
        self.private_request = None;
        self.logging_out = false; //THE NEXT DROP IS THE NEXT SESSION'S TO EXPLAIN
        self.disconnect_reason = None;

        reset_session();

        //THE BOX IS BUSY UNTIL THE WAIT IS UP
        if retrying && let Some(login) = self.login.as_mut() { login.busy = true; }

        self.dirty = true;
    }

    //SCROLLING
    /// Scrolls up, clamped to the top.
    pub fn scroll_up(&mut self, amount: u16, viewport: u16)
    {
        let total = self.wrapped_len();
        let max_offset = total.saturating_sub(viewport);
        let current = self.scroll.unwrap_or(max_offset);

        self.scroll = Some(current.saturating_sub(amount));
        self.dirty = true;
    }

    /// Scrolls down; reaching the bottom sticks to it.
    pub fn scroll_down(&mut self, amount: u16, viewport: u16)
    {
        let total = self.wrapped_len();
        let max_offset = total.saturating_sub(viewport);

        if let Some(current) = self.scroll
        {
            let next = current.saturating_add(amount);

            if next >= max_offset { self.stick_to_bottom(); } else { self.scroll = Some(next); }
        }

        self.dirty = true;
    }

    /// Sticks to the bottom.
    pub fn stick_to_bottom(&mut self)
    {
        self.scroll = None;
        self.unread = 0;
        self.dirty = true;
    }

    //THE BACKGROUND OF A WRAPPED ROW, IF ANY
    /// Returns the background of a wrapped row: a mention or a stripe.
    pub fn tint(&self, row: u16) -> Option<Style>
    {
        self.wrapped.as_ref().and_then(|wrapped| wrapped.5.get(row as usize).copied().flatten())
    }

    //RECOMPUTE THE PALETTE FROM THE INPUT
    /// Recomputes the palette from the input line.
    pub fn refresh_palette(&mut self)
    {
        let mut users = self.online.iter().map(|user| user.username.clone())
            .chain(self.offline.values().map(|(name, _)| name.clone()))
            .filter(|user| *user != self.username)
            .collect::<Vec<String>>();

        users.sort_unstable_by_key(|user| user.to_lowercase());
        users.dedup();

        self.palette.update(&self.input.text(), self.role, &users);
    }

    //WRAPPED VIEW (CACHED PER WIDTH + GENERATION)
    /// Returns the wrapped rows at a width.
    pub fn wrapped_lines(&mut self, width: u16) -> &[Line<'static>]
    {
        self.rewrap(width);

        &self.wrapped.as_ref().unwrap().2
    }

    //WHICH IMAGE'S CAPTION IS UNDER THE POINTER
    /// Returns the picture entry whose caption is under a pane cell.
    pub fn attachment_at(&mut self, column: u16, row: u16) -> Option<usize>
    {
        let pane = self.pane;

        if column < pane.x || column >= pane.x + pane.width { return None; }
        if row < pane.y || row >= pane.y + pane.height { return None; }

        let row = self.pane_offset + (row - pane.y);

        self.placements(pane.width).into_iter()
            .find(|placement| row >= placement.caption && row < placement.row)
            .map(|placement| placement.entry)
    }

    //AND WHICH URL IS, IF THE CELL IS ON ONE
    /// Returns the web link under a pane cell, if the word there is one.
    pub fn link_at(&mut self, column: u16, row: u16) -> Option<String>
    {
        let pane = self.pane;

        if column < pane.x || column >= pane.x + pane.width { return None; }
        if row < pane.y || row >= pane.y + pane.height { return None; }

        let (row, column) = self.pane_cell(column, row);
        let line = self.wrapped_lines(pane.width).get(row as usize)?;

        url(&word_at(line, column as usize)?)
    }

    //SELECTION
    //A PRESS STARTS ONE; A DRAG MAKES IT A SELECTION
    /// Starts a possible selection at a pane cell.
    ///
    /// # Returns
    /// `true` if the cell is in the pane.
    pub fn selection_start(&mut self, column: u16, row: u16) -> bool
    {
        let pane = self.pane;

        if column < pane.x || column >= pane.x + pane.width { return false; }
        if row < pane.y || row >= pane.y + pane.height { return false; }

        let cell = self.pane_cell(column, row);

        self.selection = Some(Selection { anchor: cell, cursor: cell, dragged: false });
        self.dirty = true;

        true
    }

    //A DRAG PAST AN EDGE SCROLLS THE PANE
    /// Extends the selection to a pane cell, scrolling when it is past an edge.
    pub fn selection_extend(&mut self, column: u16, row: u16)
    {
        let pane = self.pane;

        if self.selection.is_none() || pane.height == 0 { return; }

        //NAME THE ROW THE SCROLL IS ABOUT TO REVEAL
        let cell = match row
        {
            _ if row < pane.y =>
            {
                self.scroll_up(1, pane.height);

                (self.pane_offset.saturating_sub(1), self.pane_cell(column, row).1)
            },

            _ if row >= pane.y + pane.height =>
            {
                self.scroll_down(1, pane.height);

                (self.pane_offset + pane.height, self.pane_cell(column, row).1)
            },

            _ => self.pane_cell(column, row),
        };

        if let Some(selection) = self.selection.as_mut()
        {
            selection.cursor = cell;
            selection.dragged = true;
        }

        self.dirty = true;
    }

    //TOAST
    //A TOAST IN THE PANE'S BOTTOM BORDER
    /// Raises a toast in the pane's bottom border.
    pub fn notify(&mut self, text: impl Into<String>)
    {
        self.notice = Some((text.into(), Instant::now()));
        self.dirty = true;
    }

    /// Returns the toast, if it is up.
    pub fn notice(&self) -> Option<&str>
    {
        self.notice.as_ref()
            .filter(|(_, shown)| shown.elapsed() < consts::NOTICE_DURATION)
            .map(|(text, _)| text.as_str())
    }

    //TAKE THE BOXES OF THIS FRAME, HANDING BACK THE LAST FRAME'S
    /// Stores the boxes drawn this frame and returns last frame's.
    pub fn overlays_drawn(&mut self, overlays: &[Rect]) -> Vec<Rect>
    {
        let previous = std::mem::take(&mut self.overlays);

        self.overlays.extend_from_slice(overlays);

        previous
    }

    //WHETHER THE LAST FRAME SENT THIS ROW
    /// Returns whether the last frame sent this picture row with this first cell.
    pub fn picture_row_sent(&self, y: u16, symbol: &str) -> bool
    {
        self.picture_rows.iter().any(|(row, sent)| *row == y && sent == symbol)
    }

    //TAKE THIS FRAME'S PICTURE ROWS, HANDING BACK THE ONES THAT CHANGED
    /// Stores this frame's picture rows and returns those whose first cell changed.
    pub fn picture_rows_drawn(&mut self, rows: Vec<(u16, String)>) -> Vec<u16>
    {
        let changed = rows.iter()
            .filter(|row| !self.picture_rows.contains(row))
            .map(|(y, _)| *y).collect();

        self.picture_rows = rows;

        changed
    }

    //DROP THE TOAST ONCE IT IS OLD
    /// Drops the toast once it has expired.
    pub fn expire_notice(&mut self)
    {
        if self.notice.is_some() && self.notice().is_none()
        {
            self.notice = None;
            self.dirty = true;
        }
    }

    //TYPING
    //THE LINE CHANGED - WE ARE WRITING A MESSAGE
    /// Notes that the input changed; an empty line or a command resets the typing state.
    pub fn typed(&mut self)
    {
        let text = self.input.text();
        let text = text.trim_start();

        //AN EMPTY LINE OR A COMMAND IS NOT A MESSAGE
        if self.pm_username().is_some() || text.is_empty() || text.starts_with('/')
        {
            self.typing = false;
            self.typing_sent = None;

            return;
        }

        self.typing = config::read_config::<bool>("typing_indicator");
    }

    //WHETHER THE TICK OWES THE SERVER A TypingRequest
    /// Returns whether the tick owes the server a typing notice, at most one per
    /// [`TYPING_INTERVAL`](why2_chat::consts::TYPING_INTERVAL).
    pub fn take_typing(&mut self) -> bool
    {
        if self.pm_username().is_some() { self.typing = false; return false; }
        if !mem::take(&mut self.typing) { return false; }

        //ONE PER TYPING_INTERVAL, WHATEVER WAS TYPED
        if self.typing_sent.is_some_and(|sent| sent.elapsed() < chat_consts::TYPING_INTERVAL) { return false; }

        self.typing_sent = Some(Instant::now());

        true
    }

    //SOMEBODY IN OUR CHANNEL IS WRITING
    /// Records that somebody is typing.
    pub fn set_typing(&mut self, username: String)
    {
        if self.pm_username().is_some() || !config::read_config::<bool>("typing_indicator") { return; }

        //A RESTATEMENT CHANGES NOTHING ON SCREEN
        if self.typing_users.insert(username, Instant::now()).is_none() { self.dirty = true; }
    }

    //A MESSAGE IS THE PROOF THEY STOPPED
    /// Forgets that somebody is typing.
    pub fn stopped_typing(&mut self, username: &str)
    {
        if self.typing_users.remove(username).is_some() { self.dirty = true; }
    }

    //DROP WHOEVER HAS NOT RESTATED IT
    /// Drops typing notices older than [`TYPING_TIMEOUT`](why2_chat::consts::TYPING_TIMEOUT).
    pub fn expire_typing(&mut self)
    {
        let before = self.typing_users.len();

        self.typing_users.retain(|_, seen| seen.elapsed() < chat_consts::TYPING_TIMEOUT);

        if self.typing_users.len() != before { self.dirty = true; }
    }

    //WHAT THE PANE'S BORDER SAYS ABOUT IT
    /// Returns what the pane's border says about who is typing.
    pub fn typing_line(&self) -> Option<String>
    {
        let names: Vec<&str> = self.typing_users.keys().map(String::as_str).collect();

        match names.as_slice()
        {
            [] => None,
            [one] => Some(t!("typing.one", one)),
            [one, two] => Some(t!("typing.two", one, two)),
            _ => Some(tn!("typing.many", names.len())),
        }
    }

    /// Clears the selection.
    pub fn clear_selection(&mut self)
    {
        if self.selection.take().is_some() { self.dirty = true; }
    }

    //WHICH COLUMNS OF A ROW ARE SELECTED
    /// Returns which columns of a wrapped row are selected.
    pub fn selection_columns(&self, row: u16) -> Option<(u16, u16)>
    {
        let selection = self.selection?;

        if !selection.dragged { return None; }

        let (start, end) = selection.ordered();

        if row < start.0 || row > end.0 { return None; }

        let last = self.pane.width.saturating_sub(1);

        let first = if row == start.0 { start.1 } else { 0 };
        let final_column = if row == end.0 { end.1 } else { last };

        (first <= final_column).then_some((first, final_column))
    }

    //THE SELECTED TEXT
    /// Returns the selected text, sliced out of the same wrapped rows that are highlighted.
    pub fn selection_text(&mut self) -> Option<String>
    {
        let selection = self.selection?;

        if !selection.dragged { return None; }

        let width = self.pane.width;
        let (start, end) = selection.ordered();

        self.rewrap(width);

        let lines = &self.wrapped.as_ref().unwrap().2;
        let last = width.saturating_sub(1);

        let mut out: Vec<String> = Vec::new();

        for row in start.0..=end.0
        {
            let Some(line) = lines.get(row as usize) else { break };

            let first = if row == start.0 { start.1 } else { 0 };
            let final_column = if row == end.0 { end.1 } else { last };

            if first > final_column { continue; }

            out.push(slice_cells(line, first as usize, final_column as usize).trim_end().to_owned());
        }

        let text = out.join("\n");

        (!text.trim().is_empty()).then_some(text)
    }

    //A TERMINAL CELL AS A WRAPPED-VIEW PLACE
    /// Converts a terminal cell to a (wrapped row, pane column) place.
    fn pane_cell(&self, column: u16, row: u16) -> (u16, u16)
    {
        let pane = self.pane;

        let column = column.clamp(pane.x, pane.x + pane.width.saturating_sub(1)) - pane.x;
        let row = row.clamp(pane.y, pane.y + pane.height.saturating_sub(1)) - pane.y;

        (self.pane_offset + row, column)
    }

    //WHERE THE PICTURES SIT IN THE WRAPPED VIEW
    /// Returns where the pictures sit in the wrapped view at a width.
    pub fn placements(&mut self, width: u16) -> Vec<Placement>
    {
        self.rewrap(width);

        self.wrapped.as_ref().unwrap().3.clone()
    }

    /// Rewraps the pane at a width: rows, picture placements, entry starts and row tints.
    fn rewrap(&mut self, width: u16)
    {
        let stale = match &self.wrapped
        {
            Some((w, g, ..)) => *w != width || *g != self.generation,
            None => true,
        };

        if !stale { return; }

        let font = self.picker.font_size();

        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut placements: Vec<Placement> = Vec::new();
        let mut starts: Vec<u16> = Vec::with_capacity(self.messages.len());
        let mut tints: Vec<Option<Style>> = Vec::new();
        let mut stripe = self.stripe;

        //WHERE EACH MESSAGE SITS, FOR THE REPLIES
        let index: HashMap<u64, usize> = self.messages.iter().enumerate()
            .filter_map(|(entry, message)| Some((message.message_id()?, entry)))
            .collect();

        let own = self.online.iter().find(|user| user.username == self.username).map(|user| (user.id, self.color));

        for entry in 0..self.messages.len()
        {
            let row = lines.len() as u16;
            starts.push(row);

            let target = self.messages[entry].reply().and_then(|id| index.get(&id)).map(|&target| &self.messages[target]);

            lines.extend(self.theme.render(&self.messages[entry], width, target, &self.username, own));

            //A MESSAGE FROM SOMEBODY ELSE NAMING US, OR ANSWERING US
            let mentioned = match &self.messages[entry]
            {
                Entry::Message { username, text, .. } | Entry::History { username, text, .. } |
                Entry::Private { sent: false, username, text, .. } =>
                    *username != self.username && (palette::mentions(text, &self.username)
                        || target.is_some_and(|target| target.username() == Some(self.username.as_str()))),

                _ => false,
            };

            //EVERY OTHER MESSAGE GETS A STRIPE
            let striped = self.theme.message_stripes && self.messages[entry].striped();
            if striped { stripe = !stripe; }

            let tint = match (mentioned, striped && stripe)
            {
                (true, _) => Some(theme::mention()),
                (false, true) => Some(Style::new().bg(self.stripe_bg)),
                (false, false) => None,
            };

            tints.resize(lines.len(), None);
            tints[row as usize..].fill(tint);

            //AN IMAGE RESERVES ITS ROWS AS BLANK LINES
            if let Entry::Attachment { picture, .. } = &mut self.messages[entry]
            {
                let caption = row;
                let row = lines.len() as u16;

                //RESERVE THE ROWS HERE, BUILD THE PICTURE ONLY WHEN IT IS ON SCREEN
                let height = match picture
                {
                    Picture::Ready(ready) =>
                    {
                        let frame = &ready.frames[ready.current].image;
                        let (_, height) = fit_size(frame.width(), frame.height(), width, consts::IMAGE_ROWS, font);

                        ready.rows = (height.div_ceil(font.height as u32) as u16).clamp(1, consts::IMAGE_ROWS);
                        ready.rows
                    },

                    //A CAPTION WITHOUT A PICTURE RESERVES NOTHING
                    _ => 0,
                };

                placements.push(Placement { entry, caption, row, height });
                lines.extend(iter::repeat_n(Line::default(), height as usize));
                tints.resize(lines.len(), tint);
            }
        }

        tints.resize(lines.len(), None);

        self.wrapped = Some((width, self.generation, lines, placements, starts, tints));
    }

    /// Returns the number of wrapped rows.
    fn wrapped_len(&self) -> u16
    {
        self.wrapped.as_ref().map(|(_, _, lines, ..)| lines.len() as u16).unwrap_or(0)
    }
}

//FUNCTIONS
//HOW FAR ALONG, IN WHOLE PERCENT
/// Returns how far along a transfer is, in whole percent.
pub fn percent(done: u64, total: u64) -> u64
{
    match total
    {
        0 => 100,
        total => (done.min(total) * 100) / total,
    }
}

//THE SIZE A PICTURE IS DRAWN AT, NEVER LARGER THAN IT IS
//ON SCREEN OR WITHIN PRELOAD_SCREENS OF IT
/// Returns whether a picture is on screen or within
/// [`PRELOAD_SCREENS`](consts::PRELOAD_SCREENS) of it.
fn in_reach(placement: &Placement, offset: u16, height: u16) -> bool
{
    let margin = height.saturating_mul(consts::PRELOAD_SCREENS);

    placement.caption < offset.saturating_add(height).saturating_add(margin)
        && placement.row + placement.height > offset.saturating_sub(margin)
}

/// Returns the pixel size a picture is drawn at: fitted into the pane width and the row budget,
/// never enlarged.
///
/// For a $w \times h$ picture and an available area of $W$ pixels (pane columns times cell width)
/// by $H$ pixels (rows times cell height), the picture is scaled by
///
/// $$ s = \min\left(1,\ \frac{W}{w},\ \frac{H}{h}\right) $$
///
/// each side rounded and at least one pixel.
fn fit_size(width: u32, height: u32, pane: u16, rows: u16, font: FontSize) -> (u32, u32)
{
    let available_width = pane.max(1) as u32 * font.width as u32;
    let available_height = rows as u32 * font.height as u32;

    if width <= available_width && height <= available_height { return (width, height); }

    let ratio = f64::min(available_width as f64 / width as f64, available_height as f64 / height as f64);

    (((width as f64 * ratio).round() as u32).max(1), ((height as f64 * ratio).round() as u32).max(1))
}

//THE CELLS A PICTURE CLAIMS AT THAT SIZE
/// Returns the cells a picture claims at its drawn size.
pub fn picture_cells(image: &DynamicImage, pane: u16, rows: u16, font: FontSize) -> (u16, u16)
{
    let (width, height) = fit_size(image.width(), image.height(), pane, rows, font);

    ((width.div_ceil(font.width as u32) as u16).max(1).min(pane),
        (height.div_ceil(font.height as u32) as u16).clamp(1, rows))
}

//BUILD A PICTURE'S PROTOCOL AT width, UNLESS IT ALREADY IS
/// Builds a picture's protocol at a width, reusing its terminal id, unless it already is.
fn load_fitted(picker: &Picker, ready: &mut Fitted, width: u16, rows: u16)
{
    if ready.fitted == width && ready.protocol.is_some() { return; }

    let font = picker.font_size();
    let image = fit_image(&ready.frames[ready.current].image, width, rows, font);

    //REUSE THE PROTOCOL TYPE TO KEEP THE IMAGE ID
    ready.protocol = match ready.protocol.take()
    {
        Some(protocol) => Some(StatefulProtocol::new(image, font,
            protocol.background_color(), protocol.protocol_type_owned())),

        None => Some(picker.new_resize_protocol(image)),
    };

    ready.fitted = width;
}

//STEP A PICTURE'S ANIMATION IF A FRAME IS DUE
/// Steps a picture's animation if a frame is due.
///
/// # Returns
/// `true` if the frame changed.
fn step_fitted(ready: &mut Fitted, rows: u16, font: FontSize) -> bool
{
    let now = Instant::now();

    //A STILL NEVER ADVANCES
    if ready.frames.len() < 2 || ready.protocol.is_none() || now < ready.next { return false; }

    //TOO FAR BEHIND TO CATCH UP
    if now.duration_since(ready.next) > consts::ANIMATION_CATCHUP { ready.next = now; }

    while now >= ready.next
    {
        ready.current = (ready.current + 1) % ready.frames.len();
        ready.next += ready.frames[ready.current].delay;
    }

    let image = fit_image(&ready.frames[ready.current].image, ready.fitted, rows, font);

    ready.protocol = ready.protocol.take().map(|protocol|
    {
        let background = protocol.background_color();

        StatefulProtocol::new(image, font, background, protocol.protocol_type_owned())
    });

    true
}

//SHRINK A PICTURE INTO THE PANE, NEVER GROW IT
/// Shrinks a picture into the pane, never enlarging it.
fn fit_image(image: &DynamicImage, width: u16, rows: u16, font: FontSize) -> DynamicImage
{
    let (fit_width, fit_height) = fit_size(image.width(), image.height(), width, rows, font);

    match (fit_width, fit_height) == (image.width(), image.height())
    {
        true => image.clone(),
        false => image.resize_exact(fit_width, fit_height, FilterType::Triangle),
    }
}

//ONE WRAPPED LINE BETWEEN TWO CELL COLUMNS
/// Returns the whitespace-delimited word over a cell of a wrapped row.
fn word_at(line: &Line<'static>, column: usize) -> Option<String> //THE WHITESPACE-DELIMITED WORD OVER A CELL
{
    let mut word = String::new();
    let mut start = 0usize;
    let mut cell = 0usize;

    for c in line.spans.iter().flat_map(|span| span.content.chars())
    {
        let w = c.width().unwrap_or(0).max(1);

        match c.is_whitespace()
        {
            true =>
            {
                if (start..cell).contains(&column) { return Some(word); }

                word.clear();
                start = cell + w;
            },

            false => word.push(c),
        }

        cell += w;
    }

    (start..cell).contains(&column).then_some(word)
}

//A WEB LINK, WITHOUT WHAT PUNCTUATION IS ONLY LEANING ON IT
/// Returns a word as an `http`/`https` link, trimming the punctuation a link only leans on.
fn url(word: &str) -> Option<String>
{
    let mut word = word.trim_start_matches(['(', '[', '<']);

    while word.ends_with([')', ']', '>', '.', ',', '!', '?', ';', ':'])
    {
        //A CLOSING BRACKET THE LINK OPENED ITSELF IS PART OF IT
        if word.ends_with(')') && word.matches('(').count() >= word.matches(')').count() { break; }

        word = &word[..word.len() - 1];
    }

    //THE SCHEME RULE IS THE LIBRARY'S, THE LENGTH IS THIS PANE'S
    (misc::is_web_url(word) && word.len() <= consts::MAX_URL).then(|| word.to_owned())
}

/// Returns the text between two cell columns of a wrapped row; a wide glyph is taken whole.
fn slice_cells(line: &Line<'static>, from: usize, to: usize) -> String
{
    let mut out = String::new();
    let mut column = 0usize;

    for span in &line.spans
    {
        for c in span.content.chars()
        {
            let w = c.width().unwrap_or(0).max(1);

            if column + w > from && column <= to { out.push(c); }

            column += w;

            if column > to { return out; }
        }
    }

    out
}

/// Word-wraps one logical line to a width, keeping span styles.
///
/// A word longer than the width is broken where it runs out of cells.
pub fn wrap_line(line: &Line<'static>, width: u16) -> Vec<Line<'static>> //WORD-WRAP ONE LOGICAL LINE, KEEPING SPAN STYLES
{
    let width = width.max(1) as usize;

    let mut out: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut column = 0usize;

    for span in &line.spans
    {
        let style = span.style;

        for word in split_words(span.content.as_ref())
        {
            let word_width = text_width(word);

            //BREAK BEFORE A WORD THAT NO LONGER FITS
            if column + word_width > width && column > 0
            {
                out.push(Line::from(mem::take(&mut current)));
                column = 0;

                if word.chars().all(char::is_whitespace) { continue; } //DROP THE SPACE THAT CAUSED THE BREAK
            }

            if word_width > width //A SINGLE WORD LONGER THAN THE PANE - HARD SPLIT IT
            {
                let mut chunk = String::new();

                for c in word.chars()
                {
                    let w = c.width().unwrap_or(0);

                    if column + w > width && column > 0
                    {
                        current.push(Span::styled(mem::take(&mut chunk), style));
                        out.push(Line::from(mem::take(&mut current)));
                        column = 0;
                    }

                    chunk.push(c);
                    column += w;
                }

                if !chunk.is_empty() { current.push(Span::styled(chunk, style)); }
            } else
            {
                current.push(Span::styled(word.to_owned(), style));
                column += word_width;
            }
        }
    }

    out.push(Line::from(current));
    out
}

/// Splits text into alternating runs of whitespace and words.
fn split_words(text: &str) -> Vec<&str> //SPLIT INTO RUNS OF WHITESPACE AND WORDS
{
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut space: Option<bool> = None;

    for (i, c) in text.char_indices()
    {
        let is_space = c.is_whitespace();

        match space
        {
            Some(prev) if prev != is_space =>
            {
                out.push(&text[start..i]);
                start = i;
            },

            _ => {}
        }

        space = Some(is_space);
    }

    if start < text.len() { out.push(&text[start..]); }

    out
}

/// Returns the display width of text, in cells.
fn text_width(text: &str) -> usize
{
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

//SESSION STATE THAT LIVES OUTSIDE App
/// Resets the session state that lives outside [`App`]: sequence numbers, login state, channel,
/// pending uploads, and the voice and screen flags.
fn reset_session()
{
    options::set_seq(0);
    options::set_server_seq(0);
    options::set_login_state(LoginState::None);
    options::set_sending_messages(false);
    options::set_asking_password(false);
    options::set_channel(String::new());
    options::set_server_username("");
    options::set_upload_limits(Default::default());

    //A HALF-FINISHED UPLOAD IS GONE WITH THE SOCKET
    client::ACTIVE_UPLOADS.lock().unwrap().clear();
    for (_, (_, path, _)) in std::mem::take(&mut *client::CHAT_UPLOADS.lock().unwrap())
    {
        misc::drop_upload_temp(&path);
    }

    #[cfg(feature = "client_voice")]
    {
        voice_options::set_use_voice(false);
        voice_message::cancel_recording();
        voice_message::stop();
    }

    #[cfg(feature = "client_screen")]
    {
        screen_options::set_use_screen(false);
        screen_options::set_attach_screen(false);
        screen_options::set_monitor(None);
    }
}
