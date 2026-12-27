//! Copies file paths as text.

use dustterm_domain::files::FileEndpoint;

use super::FilesPane;
use crate::locale;

impl FilesPane {
    pub(super) fn copy_path_to_clipboard(
        &mut self,
        endpoint: &FileEndpoint,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let path = match endpoint {
            FileEndpoint::Local { path } => path.to_str().map(str::to_owned),
            FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => {
                Some(path.as_str().to_owned())
            }
        };
        let Some(path) = path.filter(|path| !path.chars().any(char::is_control)) else {
            self.status = Some(
                locale::text("This path cannot be copied losslessly to the text clipboard.")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path));
    }
}
