use std::{
    io,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use render::WakeMain;
use rfd::FileDialog;
use tracing::warn;

#[derive(Default)]
pub struct FolderPicker {
    pending: Option<Receiver<Option<PathBuf>>>,
}

impl FolderPicker {
    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    pub fn open(&mut self, dialog: FileDialog, wake: WakeMain) -> io::Result<()> {
        self.spawn(move || dialog.pick_folder(), wake)
    }

    pub fn take_picked(&mut self) -> Option<PathBuf> {
        let receiver = self.pending.as_ref()?;
        match receiver.try_recv() {
            Ok(picked) => {
                self.pending = None;
                picked
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                warn!("the folder picker stopped without a result");
                None
            }
        }
    }

    fn spawn(
        &mut self,
        pick: impl FnOnce() -> Option<PathBuf> + Send + 'static,
        wake: WakeMain,
    ) -> io::Result<()> {
        if self.pending.is_some() {
            return Ok(());
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::Builder::new().name("folder-picker".to_owned()).spawn(move || {
            if sender.send(pick()).is_ok() {
                wake();
            }
        })?;
        self.pending = Some(receiver);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use super::*;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    fn counting_wake() -> (WakeMain, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        (
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
            wakes,
        )
    }

    fn wait_until_closed(picker: &mut FolderPicker) -> Option<PathBuf> {
        let deadline = Instant::now() + TEST_TIMEOUT;
        while picker.is_open() {
            if let Some(path) = picker.take_picked() {
                return Some(path);
            }
            assert!(Instant::now() < deadline, "the picker never finished");
            thread::yield_now();
        }
        None
    }

    #[test]
    fn picked_folder_is_taken_once_and_wakes_the_main_thread() {
        let (wake, wakes) = counting_wake();
        let mut picker = FolderPicker::default();
        picker.spawn(|| Some(PathBuf::from("projects/game")), wake).expect("spawning failed");
        assert!(picker.is_open());

        assert_eq!(wait_until_closed(&mut picker), Some(PathBuf::from("projects/game")));
        assert!(!picker.is_open());
        assert_eq!(picker.take_picked(), None);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancelled_pick_closes_the_picker_without_a_folder() {
        let (wake, wakes) = counting_wake();
        let mut picker = FolderPicker::default();
        picker.spawn(|| None, wake).expect("spawning failed");

        assert_eq!(wait_until_closed(&mut picker), None);
        assert!(!picker.is_open());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn second_pick_is_ignored_while_one_is_open() {
        let (wake, _) = counting_wake();
        let (release, gate) = mpsc::channel::<()>();
        let mut picker = FolderPicker::default();
        picker
            .spawn(
                move || {
                    gate.recv().expect("the test dropped the gate");
                    Some(PathBuf::from("first"))
                },
                Arc::clone(&wake),
            )
            .expect("spawning failed");
        picker.spawn(|| Some(PathBuf::from("second")), wake).expect("spawning failed");

        release.send(()).expect("the picker thread stopped");
        assert_eq!(wait_until_closed(&mut picker), Some(PathBuf::from("first")));
    }

    #[test]
    fn panicking_dialog_closes_the_picker() {
        let (wake, _) = counting_wake();
        let mut picker = FolderPicker::default();
        picker.spawn(|| panic!("the dialog crashed"), wake).expect("spawning failed");

        assert_eq!(wait_until_closed(&mut picker), None);
    }
}
