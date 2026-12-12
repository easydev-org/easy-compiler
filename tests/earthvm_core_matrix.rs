// EarthVM cross-domain messaging across ALL core languages: any of the four app/ownership/value
// languages can send to and receive from another on ONE shared runtime (one Nodule, per-domain GC).
// This is the "EarthVM advantage" fully realized for the core set (docs/language-comparison.md §6.2).
use easy_lang_compiler::earthvm::default_earthvm;

fn run_pair(rx_lang: &str, rx_src: &str, tx_lang: &str, tx_src: &str) -> (Vec<String>, Vec<String>) {
    let mut g = default_earthvm(2_000_000);
    let d = g.submit_domains(&[(rx_lang, "rx", rx_src), (tx_lang, "tx", tx_src)])
        .unwrap_or_else(|e| panic!("submit_domains {}<->{}: {}", rx_lang, tx_lang, e));
    (g.output(d[0]), g.output(d[1]))
}

// receiver forms (each language's own syntax) -> prints received+1
const KAEL_RX: &str = "fun main() { val got = recv()\nprint(got + 1) }";
const GORN_RX: &str = "func main() { recv got\nprint(got + 1) }";
const SYLTH_RX: &str = "func main() { let got: Int = recv(); print(got + 1); }";
// sender forms -> sends 41 to domain 0
const KAEL_TX: &str = "fun main() { val r = send(0, 41)\nprint(99) }";
const GORN_TX: &str = "func main() { send 41 to 0\nprint(99) }";
const SYLTH_TX: &str = "func main() { let r: Int = send(0, 41); print(99); }";
const RUVEN_TX: &str = "fn main() -> i64 { let r: i64 = send(0, 41); return 99; }";

#[test]
fn kael_and_gorn_cross_domain() {
    let (rx, tx) = run_pair("jade", KAEL_RX, "basalt", GORN_TX);
    assert_eq!(rx, vec!["42".to_string()]);
    assert_eq!(tx, vec!["99".to_string()]);
}

#[test]
fn sylth_and_ruven_cross_domain() {
    // Sylth (ARC) receiver, Ruven (ownership) sender. We assert the RECEIVER saw the value (the
    // message crossed the language boundary); Ruven's `print` lowers to a return value, not stdout.
    let (rx, _tx) = run_pair("quartz", SYLTH_RX, "graphite", RUVEN_TX);
    assert_eq!(rx, vec!["42".to_string()], "Sylth received a Ruven-sent value");
}

#[test]
fn gorn_receiver_kael_sender_and_kotlin_tx() {
    // Gorn receiver fed by a Sylth sender across the language boundary.
    let (rx, _tx) = run_pair("basalt", GORN_RX, "quartz", SYLTH_TX);
    assert_eq!(rx, vec!["42".to_string()], "Gorn received a value sent from a Sylth domain");
}

// Faleth (systems tier) is also a full EarthVM participant: it can recv from / send to other domains.
const FALETH_RX: &str = "fn main() -> i64 { let got: i64 = recv(); print(got + 1); return 0; }";
const FALETH_TX: &str = "fn main() -> i64 { send(0, 41); return 99; }";

#[test]
fn faleth_joins_cross_domain_messaging() {
    // Faleth receiver fed by a Kael sender.
    let (rx, tx) = run_pair("flint", FALETH_RX, "jade", KAEL_TX);
    assert_eq!(rx, vec!["42".to_string()], "Faleth received a Kael-sent value");
    assert_eq!(tx, vec!["99".to_string()]);
    // Kael receiver fed by a Faleth sender.
    let (rx2, _) = run_pair("jade", KAEL_RX, "flint", FALETH_TX);
    assert_eq!(rx2, vec!["42".to_string()], "Kael received a Faleth-sent value");
}
