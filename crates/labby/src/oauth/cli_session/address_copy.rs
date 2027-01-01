//! What the two callers of the address check say. Both take https, and plain
//! http only for a Labby on this computer.
pub(super) struct AddressCopy {
    pub(super) https: &'static str,
    pub(super) origin: &'static str,
    pub(super) guidance: &'static str,
}

pub(super) const BROWSER_SIGN_IN: AddressCopy = AddressCopy {
    https: "Browser sign-in needs an https address, or http for a Labby on this computer",
    origin: "Browser sign-in needs only the server's address, with no path, query or password in it",
    guidance: "Use the server's own address, such as `--server https://labby.example`, or `--server http://127.0.0.1:8765` for a Labby on this computer.",
};

pub(super) const CLIENT_SETUP: AddressCopy = AddressCopy {
    https: "Client setup needs an https server address, or http for a Labby on this computer",
    origin: "Client setup needs only the server address, with no path, query or password in it",
    guidance: "Use the server's own address with --server-url, such as `https://labby.example`, or `http://127.0.0.1:8765` for a Labby on this computer.",
};

#[cfg(test)]
#[path = "address_copy_tests.rs"]
mod tests;
