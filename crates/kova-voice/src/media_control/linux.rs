//! MPRIS on the desktop session bus. Pin the unique bus owner so a restarted
//! player cannot inherit a Play command intended for its predecessor.
use std::{collections::HashMap, time::Duration};
use tokio::{runtime::Runtime, task::JoinSet, time::timeout};
use zbus::{Connection, Proxy, fdo::DBusProxy, zvariant::OwnedValue};

type Track = HashMap<String, OwnedValue>;
const LIMIT: Duration = Duration::from_millis(850);

#[derive(Default)]
pub(crate) struct Backend {
    runtime: Option<Runtime>,
    paused: Vec<(Proxy<'static>, Track)>,
    #[cfg(test)]
    bus_address: String,
}

async fn track(player: &Proxy<'_>) -> zbus::Result<Track> {
    let mut metadata: Track = player.get_property("Metadata").await?;
    metadata.retain(|k, _| {
        matches!(
            k.as_str(),
            "mpris:trackid" | "xesam:url" | "xesam:title" | "xesam:artist"
        )
    });
    Ok(metadata)
}

async fn pause_player(
    conn: Connection,
    owner: String,
) -> zbus::Result<Option<(Proxy<'static>, Track)>> {
    let player = zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
        .destination(owner)?
        .path("/org/mpris/MediaPlayer2")?
        .interface("org.mpris.MediaPlayer2.Player")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    if player.get_property::<String>("PlaybackStatus").await? != "Playing"
        || !player.get_property::<bool>("CanPause").await?
        || !player.get_property::<bool>("CanPlay").await?
    {
        return Ok(None);
    }
    let id = track(&player).await?;
    let track_id = id
        .get("mpris:trackid")
        .and_then(|v| <&zbus::zvariant::ObjectPath>::try_from(v).ok())
        .is_some_and(|path| path.as_str() != "/org/mpris/MediaPlayer2/TrackList/NoTrack");
    let named = ["xesam:url", "xesam:title"]
        .iter()
        .filter_map(|key| id.get(*key))
        .any(|v| <&str>::try_from(v).is_ok_and(|s| !s.trim().is_empty()));
    if !(track_id || named) || player.get_property::<String>("PlaybackStatus").await? != "Playing" {
        return Ok(None);
    }
    player.call_method("Pause", &()).await?;
    Ok(Some((player, id)))
}

impl Backend {
    pub(super) fn pause(&mut self) {
        if self.runtime.is_none() {
            self.runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok();
        }
        let Some(rt) = &self.runtime else { return };
        rt.block_on(async {
            let _ = timeout(LIMIT, async {
                #[cfg(not(test))]
                let conn = Connection::session().await?;
                #[cfg(test)]
                let conn = zbus::connection::Builder::address(self.bus_address.as_str())?
                    .build()
                    .await?;
                let bus = DBusProxy::new(&conn).await?;
                let mut owners = std::collections::HashSet::new();
                let mut tasks = JoinSet::new();
                for name in bus.list_names().await? {
                    if name.starts_with("org.mpris.MediaPlayer2.")
                        && let Ok(owner) = bus.get_name_owner(name.into()).await
                        && owners.insert(owner.to_string())
                    {
                        tasks.spawn(pause_player(conn.clone(), owner.to_string()));
                    }
                }
                while let Some(result) = tasks.join_next().await {
                    if let Ok(Ok(Some(session))) = result {
                        self.paused.push(session);
                    }
                }
                Ok::<_, zbus::Error>(())
            })
            .await;
        });
    }

    pub(super) fn restore(&mut self) {
        let Some(rt) = &self.runtime else { return };
        rt.block_on(async {
            let mut tasks = JoinSet::new();
            for (player, id) in self.paused.drain(..) {
                tasks.spawn(async move {
                    if player.get_property::<String>("PlaybackStatus").await? == "Paused"
                        && track(&player).await? == id
                    {
                        player.call_method("Play", &()).await?;
                    }
                    Ok::<_, zbus::Error>(())
                });
            }
            let _ = timeout(LIMIT, tasks.join_all()).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        sync::{Arc, Mutex},
    };

    struct Bus(Child);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    #[derive(Clone)]
    struct Player(Arc<Mutex<(&'static str, u32, Vec<&'static str>)>>);

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl Player {
        #[zbus(property)]
        fn playback_status(&self) -> String {
            self.0.lock().unwrap().0.into()
        }
        #[zbus(property)]
        fn can_pause(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_play(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn metadata(&self) -> Track {
            let id = self.0.lock().unwrap().1;
            if id == 0 {
                return HashMap::new();
            }
            let path = zbus::zvariant::ObjectPath::try_from(format!("/track/{id}")).unwrap();
            HashMap::from([("mpris:trackid".into(), path.into())])
        }
        fn pause(&self) {
            let mut p = self.0.lock().unwrap();
            p.0 = "Paused";
            p.2.push("Pause");
        }
        fn play(&self) {
            let mut p = self.0.lock().unwrap();
            p.0 = "Playing";
            p.2.push("Play");
        }
    }

    #[test]
    fn private_mpris_resumes_only_unchanged_playback() {
        let mut bus = Bus(Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap());
        let address = BufReader::new(bus.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let server = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mut connections = Vec::new();
        let mut players = Vec::new();
        for (index, status) in ["Playing", "Paused", "Playing", "Playing", "Playing"]
            .into_iter()
            .enumerate()
        {
            let player = Player(Arc::new(Mutex::new((status, 1, vec![]))));
            connections.push(server.block_on(async {
                zbus::connection::Builder::address(address.as_str())
                    .unwrap()
                    .name(format!("org.mpris.MediaPlayer2.test{index}"))
                    .unwrap()
                    .serve_at("/org/mpris/MediaPlayer2", player.clone())
                    .unwrap()
                    .build()
                    .await
                    .unwrap()
            }));
            players.push(player);
        }
        let mut backend = Backend {
            bus_address: address,
            ..Default::default()
        };
        players[4].0.lock().unwrap().1 = 0;
        backend.pause();
        assert_eq!(backend.paused.len(), 3);
        players[2].0.lock().unwrap().1 = 2;
        players[3].0.lock().unwrap().0 = "Stopped";
        backend.restore();
        backend.restore();
        assert_eq!(players[0].0.lock().unwrap().2, ["Pause", "Play"]);
        assert!(players[1].0.lock().unwrap().2.is_empty());
        assert!(players[4].0.lock().unwrap().2.is_empty());
        for player in &players[2..4] {
            assert_eq!(player.0.lock().unwrap().2, ["Pause"]);
        }
    }
}
