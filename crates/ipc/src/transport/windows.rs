use std::io;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};

pub type Connection = NamedPipeClient;
pub type Incoming = NamedPipeServer;

fn name() -> io::Result<String> {
    let user = std::env::var("USERNAME").map_err(io::Error::other)?;
    Ok(format!(r"\\.\pipe\hidppd-{user}"))
}

pub(super) async fn connect() -> io::Result<Connection> {
    ClientOptions::new().open(name()?)
}

pub struct Listener(NamedPipeServer);
impl Listener {
    pub fn bind() -> io::Result<Self> {
        ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(name()?)
            .map(Self)
    }
    pub async fn accept(&mut self) -> io::Result<Incoming> {
        self.0.connect().await?;
        let next = ServerOptions::new()
            .reject_remote_clients(true)
            .create(name()?)?;
        Ok(std::mem::replace(&mut self.0, next))
    }
}
