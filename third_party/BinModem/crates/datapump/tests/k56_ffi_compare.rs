use datapump::k56;
use datapump::v90::network::Network;
use datapump::v90::server::Line as ServerLine;
use datapump::v90::startup::Status;
use datapump::v90::ucode::Law;

fn up_bit(i: usize) -> bool { (i.wrapping_mul(0x85EB_CA77) >> 7) & 1 == 1 }

#[test]
fn compare_gate_variants() {
    for gate in ["server_connected", "client_connected", "both"] {
        let mut net = Network::new(Law::Mu, 8000.0).with_delay(0.020, 8000.0).with_noise(1e-5);
        let mut server = ServerLine::k56(8000.0, 0.0);
        let mut client = k56::client::Line::new(8000.0);
        let mut up = Vec::new();
        let block: Vec<bool> = (0..20_000).map(up_bit).collect();
        let mut sent = false;
        let mut got = Vec::new();
        for _ in 0..(60.0 * 8000.0) as usize {
            let to_server = net.up(&up);
            up.clear();
            let from_server = server.step(to_server);
            for x in net.down(from_server) {
                let from_client = client.step(x);
                up.push(from_client);
            }
            let server_up = matches!(server.status(), Status::Connected { .. });
            let client_up = matches!(client.status(), k56::client::LineStatus::Connected { .. });
            let go = match gate {
                "server_connected" => server_up && client.accepts_bits(),
                "client_connected" => client_up && client.accepts_bits(),
                _ => server_up && client_up && client.accepts_bits(),
            };
            if go && !sent {
                client.send_bits(&block);
                sent = true;
            }
            got.extend(server.modem_mut().take_bits());
            if sent && got.len() >= 10_000 { break; }
        }
        let find = |got: &[bool], sent: &[bool]| got.windows(sent.len()).any(|w| w == sent);
        eprintln!("{gate}: sent={sent} got={} found2k={} found1k={}", got.len(), find(&got, &block[..2000]), find(&got, &block[..1000]));
        if got.len() >= 1000 {
            eprintln!("  head {:?}", &got[..40]);
        }
    }
}
