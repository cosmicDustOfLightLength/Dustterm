//! The question about the master password, asked by the vault and answered in the window.

use std::sync::{Mutex, PoisonError};

use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

pub const MIN_MASTER_PASSWORD: usize = 10;

/// Refuses only passwords that a program would guess at once. Returns what is wrong.
pub fn master_password_problem(password: &str) -> Option<&'static str> {
    if password.chars().count() < MIN_MASTER_PASSWORD {
        return Some("The master password needs at least 10 characters");
    }
    let mut different = password.to_lowercase().chars().collect::<Vec<_>>();
    different.sort_unstable();
    different.dedup();
    let steps = password
        .chars()
        .zip(password.chars().skip(1))
        .filter(|(left, right)| u32::from(*left).abs_diff(u32::from(*right)) <= 1)
        .count();
    (different.len() < 5 || steps + 2 >= password.chars().count())
        .then_some("This master password is too easy to guess")
}

/// Dropping the question without an answer refuses it.
#[derive(Debug)]
pub struct MasterPasswordQuestion {
    /// The previous answer did not open the vault.
    pub wrong: bool,
    answer: oneshot::Sender<Zeroizing<String>>,
}

impl MasterPasswordQuestion {
    pub fn answer(self, password: Zeroizing<String>) {
        let _ = self.answer.send(password);
    }
}

#[derive(Default)]
pub struct MasterPasswordPrompt {
    windows: Mutex<Vec<mpsc::UnboundedSender<MasterPasswordQuestion>>>,
}

impl MasterPasswordPrompt {
    /// The newest window that is still open gets the questions.
    pub fn listen(&self) -> mpsc::UnboundedReceiver<MasterPasswordQuestion> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(sender);
        receiver
    }

    /// Waits for the user, so it has to run outside the asynchronous threads.
    pub fn ask_blocking(&self, wrong: bool) -> Option<Zeroizing<String>> {
        let window = {
            let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
            windows.retain(|window| !window.is_closed());
            windows.last()?.clone()
        };
        let (answer, answered) = oneshot::channel();
        window.send(MasterPasswordQuestion { wrong, answer }).ok()?;
        answered.blocking_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_passwords_guessed_at_once_are_refused() {
        for bad in ["", "krótkie", "aaaaaaaaaaaa", "1234567890", "abababababab", "abcdefghijkl"] {
            assert!(master_password_problem(bad).is_some(), "{bad}");
        }
        for good in ["koń bateria zszywka", "Zażółć-gęślą-7"] {
            assert_eq!(master_password_problem(good), None, "{good}");
        }
    }

    #[test]
    fn the_window_answers_or_refuses() {
        let prompt = MasterPasswordPrompt::default();
        assert!(prompt.ask_blocking(false).is_none(), "nobody listens");
        let mut questions = prompt.listen();
        // A second window was opened and closed again.
        drop(prompt.listen());
        let window = std::thread::spawn(move || {
            let first = questions.blocking_recv().unwrap();
            assert!(!first.wrong);
            first.answer(Zeroizing::new("secret".to_owned()));
            let second = questions.blocking_recv().unwrap();
            assert!(second.wrong);
            drop(second);
        });
        assert_eq!(prompt.ask_blocking(false).unwrap().as_str(), "secret");
        assert!(prompt.ask_blocking(true).is_none());
        window.join().unwrap();
        assert!(prompt.ask_blocking(false).is_none(), "the window is gone");
    }
}
