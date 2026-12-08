//! K56flex from V.8 bis to data, as the server runs it.
//!
//! The server's V.8 bis answerer offers K56flex (CRe, the real server's CL,
//! ACK(1)); the caller answers CRe with CRd and selects K56flex. V.8 then
//! agrees V.34 (a JM that selected V.90 would end K56flex), and the server's
//! `Digital::k56` runs V.34's phase 2 with the K56flex flag, K56flex's own
//! training, and data. The far end is the client of `k56::client`.

use std::collections::VecDeque;

use datapump::k56;
use datapump::v8 as v8line;
use datapump::v8bis_station::{OnCr, OnMr, Station, Status as BisStatus};
use datapump::v90::network::Network;
use datapump::v90::server::Line as ServerLine;
use datapump::v90::ucode::Law;
use v8::{CallFunction, Modulation, Modulations};

const FS: f64 = 8000.0;

fn server_v8() -> v8line::Modem {
    v8line::Modem::new(
        v8line::Role::Answering,
        CallFunction::Data,
        Modulations::of(&[Modulation::V34Duplex, Modulation::V32bis]),
        FS,
    )
    .offering_lapm()
    .offering_k56_v8bis()
}

/// V.8 bis first, then V.8, then K56flex, through a mu-law network.
#[test]
fn k56flex_goes_from_v8bis_through_v8_to_data() {
    let mut net = Network::new(Law::Mu, FS).with_delay(0.020, FS).with_noise(1e-5);
    let mut server = server_v8();
    let mut client_bis = Station::calling(k56::ns::capabilities(false), FS)
        .replying(OnMr::Ms, OnCr::Crd)
        .dialling_k56(true);
    let mut client_v8: Option<v8line::Modem> = None;
    let mut server_k56: Option<ServerLine> = None;
    let mut client_k56: Option<k56::client::Line> = None;
    let mut up: VecDeque<f64> = VecDeque::new();
    let mut down: VecDeque<f64> = VecDeque::new();
    let mut server_k56_selected = false;
    let mut client_k56_selected = false;
    let mut server_v8_done = false;
    let mut client_v8_done = false;

    for _ in 0..(60.0 * FS) as usize {
        // Server's V.8 bis / V.8 / K56flex.
        let to_server = down.pop_front().unwrap_or(0.0);
        let from_server = if let Some(k56) = server_k56.as_mut() {
            k56.step(to_server)
        } else {
            let out = server.step(to_server);
            if server.k56_agreed() {
                server_k56_selected = true;
            }
            if !server_v8_done && matches!(server.status(), v8line::Status::Agreed(Modulation::V34Duplex)) {
                server_v8_done = true;
                assert!(server_k56_selected, "V.8 agreed V.34 without K56flex being selected");
                let joint = server.joint_menu().expect("the server sent a JM");
                assert!(joint.pcm.is_none(), "the server's JM offered PCM after K56flex: {joint:?}");
                server_k56 = Some(ServerLine::k56(FS, 0.0));
            }
            out
        };

        // Client's V.8 bis, then V.8, then K56flex.
        let to_client = up.pop_front().unwrap_or(0.0);
        let from_client = if let Some(k56) = client_k56.as_mut() {
            k56.step(to_client)
        } else if let Some(v8) = client_v8.as_mut() {
            let out = v8.step(to_client);
            if !client_v8_done && matches!(v8.status(), v8line::Status::Agreed(Modulation::V34Duplex)) {
                client_v8_done = true;
                assert!(client_k56_selected, "client V.8 agreed V.34 without K56flex");
                client_k56 = Some(k56::client::Line::new(FS));
            }
            out
        } else {
            let out = client_bis.step(to_client);
            if let BisStatus::Selected(sel) = client_bis.status() {
                assert!(sel.k56(), "the client did not select K56flex");
                client_k56_selected = true;
                client_v8 = Some(
                    v8line::Modem::new(
                        v8line::Role::Calling,
                        CallFunction::Data,
                        Modulations::of(&[Modulation::V34Duplex, Modulation::V32bis]),
                        FS,
                    )
                    .offering_lapm(),
                );
            }
            out
        };

        up.push_back(from_server);
        down.push_back(from_client);
        let _ = &mut net;

        let server_up = server_k56.as_ref().is_some_and(|k| {
            matches!(k.status(), datapump::v90::startup::Status::Connected { .. })
        });
        let client_up = client_k56.as_ref().is_some_and(|k| {
            matches!(k.status(), k56::client::LineStatus::Connected { .. }) && k.accepts_bits()
        });
        if server_up && client_up {
            // Data both ways.
            let down_bits: Vec<bool> = (0..20_000).map(|k| (k * 7919) % 11 < 5).collect();
            let up_bits: Vec<bool> = (0..20_000).map(|k| (k * 104_729) % 13 < 6).collect();
            let _ = server_k56.as_mut().unwrap().modem_mut().take_bits();
            let _ = client_k56.as_mut().unwrap().take_bits();
            server_k56.as_mut().unwrap().modem_mut().send_bits(&down_bits);
            client_k56.as_mut().unwrap().send_bits(&up_bits);
            let (mut got_down, mut got_up) = (Vec::new(), Vec::new());
            for _ in 0..(3.0 * FS) as usize {
                let to_server = down.pop_front().unwrap_or(0.0);
                let from_server = server_k56.as_mut().unwrap().step(to_server);
                let to_client = up.pop_front().unwrap_or(0.0);
                let from_client = client_k56.as_mut().unwrap().step(to_client);
                up.push_back(from_server);
                down.push_back(from_client);
                got_down.extend(client_k56.as_mut().unwrap().take_bits());
                got_up.extend(server_k56.as_mut().unwrap().modem_mut().take_bits());
            }
            let find = |got: &[bool], sent: &[bool]| got.windows(sent.len()).any(|w| w == sent);
            assert!(find(&got_down, &down_bits), "downstream data did not arrive whole");
            assert!(find(&got_up, &up_bits), "upstream data did not arrive whole");
            return;
        }
    }
    panic!(
        "no K56flex data: server v8 done {server_v8_done} (k56 selected {server_k56_selected}), \
         client v8 done {client_v8_done} (k56 selected {client_k56_selected}), \
         server k56 {:?}, client k56 {:?}",
        server_k56.as_ref().map(|k| k.status()),
        client_k56.as_ref().map(|k| k.status()),
    );
}
