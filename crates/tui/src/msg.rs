//! The root message type: input, root actions, command failures, and one variant per screen
//! wrapping that screen's own messages (decision D-4c.7 C6).

use crate::keys::{Action, Key};
use crate::remote::{Caller, RemoteError};
use crate::screens::{
    ScreenId, activity, admin, audit, browser, login, operator, palette, preview, queue, search,
    share,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// A key press, resolved against the binding table of the active screen.
    Key(Key),
    /// An action from the palette or a screen, as if its key had been pressed.
    Action(Action),
    /// A command of `screen` failed. The root shows the error, then hands it to the screen.
    Failed {
        screen: ScreenId,
        error: RemoteError,
    },
    /// The caller is signed in (`GET /v1/me` answered): keep their capabilities and, on the
    /// login page, open the start route.
    SignedIn(Caller),
    Login(login::Msg),
    Browser(browser::Msg),
    Queue(queue::Msg),
    Activity(activity::Msg),
    Preview(preview::Msg),
    Share(share::Msg),
    Search(search::Msg),
    Palette(palette::Msg),
    Audit(audit::Msg),
    /// A message of an admin screen; `screens/admin` routes it.
    Admin(admin::Msg),
    /// A message of an operator screen; `screens/operator` routes it.
    Operator(operator::Msg),
}
