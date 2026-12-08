//! K56flex through the FFI, as C drives it: `bm_create_v90` with V90_K56=1
//! against the K56flex client of `datapump`, V.8 bis and V.8 and all, over
//! the simulated G.711 network.
//!
//! What it proves: V.8 bis selects K56flex, V.8 agrees V.34 (not V.90),
//! phase 2 carries the K56flex flag, K56flex's own training reaches data,
//! and bits cross both ways whole.

use std::os::raw::{c_int, c_void};

use binmodemffi::*;
use datapump::k56;
use datapump::v8 as v8line;
use datapump::v8bis_station::{OnCr, OnMr, Station, Status as BisStatus};
use datapump::v90::network::Network;
use datapump::v90::ucode::Law;
use v8::{CallFunction, Modulation, Modulations};

/// The FFI's line, the network's codec side.
const NET_FS: f64 = 8000.0;
/// The analogue client's line rate, as in datapump's own V.90 calls.
const FS: f64 = 16_000.0;

fn down_bit(i: usize) -> bool {
    (i.wrapping_mul(0x9E37_79B1) >> 13) & 1 == 1
}
fn up_bit(i: usize) -> bool {
    (i.wrapping_mul(0x85EB_CA77) >> 7) & 1 == 1
}

struct TxCtx { armed: bool, sent: usize }
struct RxCtx { armed: bool, recv: Vec<bool> }

extern "C" fn get_bit(user: *mut c_void) -> c_int {
    let ctx = unsafe { &mut *(user as *mut TxCtx) };
    if !ctx.armed { return 1; }
    let bit = down_bit(ctx.sent);
    ctx.sent += 1;
    bit as c_int
}
extern "C" fn put_bit(user: *mut c_void, bit: c_int) {
    let ctx = unsafe { &mut *(user as *mut RxCtx) };
    if ctx.armed { ctx.recv.push(bit != 0); }
}

fn contains(got: &[bool], sent: &[bool]) -> bool {
    got.windows(sent.len()).any(|w| w == sent)
}

#[test]
fn k56flex_connects_through_the_ffi_and_carries_bits() {
    unsafe {
        std::env::set_var("V90_K56", "1");
        std::env::set_var("V90_ERROR_CONTROL", "0");
        std::env::set_var("ECHO_TAPS", "0");
        std::env::remove_var("V8BIS_ENABLE");
    }
    let mut tx = TxCtx { armed: false, sent: 0 };
    let mut rx = RxCtx { armed: false, recv: Vec::new() };
    let end = bm_create_v90(
        1,
        Some(get_bit),
        &mut tx as *mut TxCtx as *mut c_void,
        Some(put_bit),
        &mut rx as *mut RxCtx as *mut c_void,
    );
    assert!(!end.is_null());

    // The FFI is the digital server on the codec side; the client is the
    // analogue K56flex modem at the line's rate.
    let mut net = Network::new(Law::Mu, FS).with_delay(0.020, FS).with_noise(1e-5);
    let mut bis = Some(Station::calling(k56::ns::capabilities(false), FS)
        .replying(OnMr::Ms, OnCr::Crd)
        .dialling_k56(true));
    let mut far_v8: Option<v8line::Modem> = None;
    let mut far_k56: Option<k56::client::Line> = None;
    let mut up: Vec<f64> = Vec::new();
    let mut ticks = 0u64;
    let expect_down: Vec<bool> = (0..1000).map(down_bit).collect();
    let up_block: Vec<bool> = (0..20_000).map(up_bit).collect();
    let mut far_recv = Vec::new();
    let mut upstream_recv = Vec::new();
    let mut gated = false;
    let mut sent_up_block = false;

    for _ in 0..(60.0 * NET_FS) as usize {
        ticks += 1;
        let to_end = net.up(&up);
        up.clear();
        let out = bm_step(end, (to_end * 32768.0).round().clamp(-32768.0, 32767.0) as c_int);
        let status = bm_status(end);
        assert_ne!(status, BM_FAILED, "server failed: {}", failure(end));
        if ticks % 160 == 0 {
            bm_service(end);
        }
        if gated {
            upstream_recv.extend(rx.recv.drain(..));
        } else {
            rx.recv.clear();
        }

        for to_far in net.down(out as f64 / 32768.0) {
            let from_far = if let Some(k) = far_k56.as_mut() {
                k.step(to_far)
            } else if let Some(v8) = far_v8.as_mut() {
                let out = v8.step(to_far);
                if matches!(v8.status(), v8line::Status::Agreed(Modulation::V34Duplex)) {
                    far_k56 = Some(k56::client::Line::new(FS));
                }
                out
            } else if let Some(b) = bis.as_mut() {
                let out = b.step(to_far);
                if let BisStatus::Selected(sel) = b.status() {
                    assert!(sel.k56(), "caller did not select K56flex");
                    far_v8 = Some(v8line::Modem::new(
                        v8line::Role::Calling,
                        CallFunction::Data,
                        Modulations::of(&[Modulation::V34Duplex, Modulation::V32bis]),
                        FS,
                    ).offering_lapm());
                    bis = None;
                }
                out
            } else {
                0.0
            };
            up.push(from_far);
        }

        if let Some(k) = far_k56.as_mut() {
            let client_up = matches!(k.status(), k56::client::LineStatus::Connected { .. });
            if !gated && status == BM_CONNECTED && client_up && k.accepts_bits() {
                // Both ends in data mode: open the gates and start the
                // upstream block.
                gated = true;
                bm_flush_rx(end);
                rx.recv.clear();
                let _ = k.take_bits();
                k.send_bits(&up_block);
                sent_up_block = true;
                tx.armed = true;
                rx.armed = true;
            }
            let got = k.take_bits();
            if gated {
                far_recv.extend(got);
            }
        }
        // The server drops B1 frames from the start of the upstream, so
        // collect well past them before looking for the block.
        if gated && far_recv.len() >= 2000 && upstream_recv.len() >= 10_000 {
            break;
        }
    }

    assert!(gated, "K56flex never reached data mode: {}", phase(end));
    assert!(sent_up_block, "the client never reached data mode");
    assert!(upstream_recv.len() >= 1000, "only {} bits received upstream", upstream_recv.len());
    assert!(far_recv.len() >= 1000, "only {} bits received downstream", far_recv.len());
    let up_window: Vec<bool> = up_block[..2000].to_vec();
    assert!(contains(&far_recv, &expect_down), "downstream data did not arrive whole");
    assert!(contains(&upstream_recv, &up_window), "upstream data did not arrive whole");

    let down_rate = bm_rate_tx(end);
    let up_rate = bm_rate_rx(end);
    eprintln!("K56flex rates: down {down_rate}, up {up_rate}, phase {}", phase(end));
    assert!(down_rate >= 32_000, "downstream {down_rate}");
    assert!(up_rate > 0, "upstream {up_rate}");
    assert!(phase(end).contains("K56flex"), "phase {}", phase(end));
    bm_destroy(end);
}

fn failure(end: *mut Answerer) -> String {
    unsafe { std::ffi::CStr::from_ptr(bm_failure(end)) }.to_string_lossy().into_owned()
}
fn phase(end: *mut Answerer) -> String {
    unsafe { std::ffi::CStr::from_ptr(bm_phase(end)) }.to_string_lossy().into_owned()
}
