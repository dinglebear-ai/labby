//! What the two callers of the address check say, and which addresses they take.
pub(super) struct AddressCopy {
    /// Whether plain HTTP to this computer is accepted. A bearer token may be
    /// sent there; browser sign-in needs https.
    pub(super) loopback_http: bool,
    pub(super) https: &'static str,
    pub(super) origin: &'static str,
    pub(super) guidance: &'static str,
}

pub(super) const BROWSER_SIGN_IN: AddressCopy = AddressCopy {
    loopback_http: false,
    https: "Browser sign-in needs an https address",
    origin: "Browser sign-in needs only the server's address, with no path, query or password in it",
    guidance: "Use the server's own address, such as `--server https://labby.example`. For a Labby at another kind of address, set LABBY_SERVER_URL and LABBY_MCP_HTTP_TOKEN instead of signing in.",
};

pub(super) const CLIENT_SETUP: AddressCopy = AddressCopy {
    loopback_http: true,
    https: "Client setup needs an https server address, or http for a Labby on this computer",
    origin: "Client setup needs only the server address, with no path, query or password in it",
    guidance: "Use the server's own address with --server-url, such as `https://labby.example`, or `http://127.0.0.1:8765` for a Labby on this computer.",
};

#[cfg(test)]
#[path = "address_copy_tests.rs"]
mod tests;
