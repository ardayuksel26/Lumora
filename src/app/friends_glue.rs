//! Glue between the friends screen and the rest of the app (actions, room friends, joins).

use super::*;

use std::sync::Arc;
use std::time::Instant;

use iced::Task;
use lumora_proto::NetCommand;

use crate::media;
use crate::screens::{friends, room};
use crate::update;

impl App {
    /// Hands a source photo (from the camera modal or the gallery picker) to the friends
    /// screen, which opens its crop editor on it.
    pub(super) fn apply_avatar_result(&mut self, src: Option<::image::RgbaImage>) -> Task<Message> {
        let (task, actions) = self.friends.update(friends::Message::AvatarPicked(src.map(Arc::new)), self.me.as_ref());
        let extra = self.run_friend_actions(actions);
        Task::batch([task.map(Message::Friends), extra])
    }

    /// Tells the room about my contacts (full-control labels, nicknames, "Arkadaş ekle").
    pub(super) fn sync_room_friends(&mut self) {
        if let Some(room) = self.room.as_mut() {
            let friends = self
                .friends
                .friends
                .iter()
                .map(|f| (f.id.clone(), room::RoomFriend { status: f.status, nickname: f.nickname.clone() }))
                .collect();
            room.set_friends(friends);
        }
    }
}

impl App {
    /// Sends a friends-related command (MOCK-ONLY: to the fake backend instead of `net`).
    pub(super) fn send_friend_command(&mut self, cmd: NetCommand) {
        #[cfg(feature = "mock-media")]
        self.mock_friends.handle(cmd);
        #[cfg(not(feature = "mock-media"))]
        let _ = self.commands.send(cmd);
    }

    pub(super) fn run_friend_actions(&mut self, actions: Vec<friends::Action>) -> Task<Message> {
        let mut tasks = Vec::new();
        for action in actions {
            match action {
                friends::Action::Command(cmd) => self.send_friend_command(cmd),
                friends::Action::JoinRoom { ticket } => {
                    // Same as accepting a call: whatever we were ringing is over once we move rooms.
                    if self.calls.awaiting_room() {
                        self.room_drop.abandon(Instant::now());
                    }
                    if let Some(mut f) = self.calls.cancel() {
                        f.created_room = false;
                        tasks.push(self.finish_call(f));
                    }
                    tasks.push(self.join_ticket(ticket));
                }
                friends::Action::Call { to } => tasks.push(self.start_call(to)),
                friends::Action::OpenCameraModal => match media::avatar::AvatarCamera::start() {
                    Ok(cam) => self.avatar_cam = Some(AvatarCamState::new(cam)),
                    Err(e) => self.friends.notice(format!("Kamera açılamadı: {e}"), Instant::now()),
                },
                friends::Action::OpenGalleryPicker => {
                    tasks.push(Task::perform(media::avatar::pick_from_gallery(), Message::GalleryPicked));
                }
                friends::Action::CheckForUpdates => {
                    self.manual_check = ManualCheck::Checking;
                    tasks.push(Task::perform(update::check(), |result| Message::UpdateChecked { manual: true, result }));
                }
                friends::Action::InstallUpdate => tasks.push(Task::done(Message::UpdateClicked)),
            }
        }
        Task::batch(tasks)
    }

    /// Joins `ticket`; accepting while in a room first leaves that room.
    pub(super) fn join_ticket(&mut self, ticket: String) -> Task<Message> {
        let mut task = Task::none();
        if let Some(mut room) = self.room.take() {
            task = room.teardown(&mut self.media).map(Message::Room);
            let _ = self.commands.send(NetCommand::LeaveRoom);
        }
        self.display_name = self.friends.profile_name().to_string();
        self.home.busy = true;
        self.room_drop.join_sent();
        let display_name = self.display_name.clone();
        let _ = self.commands.send(NetCommand::JoinRoom { ticket, display_name });
        task
    }
}
