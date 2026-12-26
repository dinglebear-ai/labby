//! Static address validation wording for the two callers; no URL validation here.
pub(super) struct AddressCopy {
    pub(super) https: &'static str,
    pub(super) origin: &'static str,
    pub(super) guidance: &'static str,
}

pub(super) const BROWSER_SIGN_IN: AddressCopy = AddressCopy {
    https: "Browser sign-in needs an https address",
    origin: "Browser sign-in needs only the server's address, with no path, query or password in it",
    guidance: "Use the server's own address, such as `--server https://labby.example`. For a Labby at another kind of address, set LABBY_SERVER_URL and LABBY_MCP_HTTP_TOKEN instead of signing in.",
};

pub(super) const CLIENT_SETUP: AddressCopy = AddressCopy {
    https: "Client setup needs an HTTPS server address",
    origin: "Client setup needs only the server address, with no path, query or password in it",
    guidance: "Use the server's own HTTPS address with --server-url. This setup command requires HTTPS.",
};

#[cfg(test)]
#[path = "address_copy_tests.rs"]
mod tests;
