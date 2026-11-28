//! Manual test: `cargo run -p lumora-net --example cli_chat -- create <name>`
//! or `-- join <ticket> <name>`. Type lines to chat, `/leave` to leave, Ctrl+C to quit.

use lumora_proto::{NetCommand, NetEvent};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match args.as_slice() {
        [c, name] if c == "create" => NetCommand::CreateRoom { display_name: name.clone() },
        [c, ticket, name] if c == "join" => NetCommand::JoinRoom {
            ticket: ticket.clone(),
            display_name: name.clone(),
        },
        _ => {
            eprintln!("usage: cli_chat create <name> | cli_chat join <ticket> <name>");
            return;
        }
    };

    let mut net = lumora_net::start();
    net.commands.send(cmd).unwrap();

    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut buf = String::new();
        while stdin.read_line(&mut buf).unwrap_or(0) > 0 {
            let _ = line_tx.send(buf.trim().to_string());
            buf.clear();
        }
    });

    loop {
        tokio::select! {
            ev = net.events.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    NetEvent::Ready { me } => println!("* ready, id {}", me.id.0),
                    NetEvent::RoomJoined { ticket, is_host, peers } => {
                        println!("* room joined (host: {is_host}), {} known peers", peers.len());
                        println!("* ticket: {ticket}");
                    }
                    NetEvent::PeerJoined(p) => println!("* {} joined", p.name),
                    NetEvent::PeerLeft(id) => println!("* peer left: {}", id.0),
                    NetEvent::Chat(m) => println!("<{}> {}", m.from.name, m.text),
                    NetEvent::RoomLeft { reason } => println!("* left room ({reason:?})"),
                    NetEvent::Error(e) => println!("! {e}"),
                    NetEvent::Typing { peer, typing } => println!("* {} typing: {typing}", peer.0),
                    other => println!("* {other:?}"),
                }
            }
            line = line_rx.recv() => {
                let Some(line) = line else { break };
                if line == "/leave" {
                    let _ = net.commands.send(NetCommand::LeaveRoom);
                } else if !line.is_empty() {
                    let _ = net.commands.send(NetCommand::SendChat { text: line });
                }
            }
        }
    }
}
