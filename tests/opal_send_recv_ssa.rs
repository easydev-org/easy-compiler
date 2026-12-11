// Opal send/recv now LOWER to SSA (SendMsgTo/RecvMsg). Full cross-domain container marshaling
// (list objects on the shared Nodule heap) still uses the Nodule-backed runtime; this pins the
// lowering so send/recv programs reach SSA.
use easy_lang_compiler::opal;

#[test]
fn send_recv_lower_to_ssa() {
    assert!(opal::to_ssa("let xs = [10, 20, 30]\nsend(xs, 1)\nprint(len(xs))").is_ok());
    assert!(opal::to_ssa("let got = recv()\nprint(len(got))").is_ok());
}
