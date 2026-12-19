//! Real test of the Home Assistant token creation against a server.
//! `ZL_ADDR=http://host:8123 ZL_USER=name ZL_PASS=... [ZL_OTP=123456] cargo run -p zerolab-core --example ha_token`
//! Prints whether it worked and the length of the token, never the token. Creates a token "ZeroLab test" (Profile > Security).
use zerolab_core::ha_token::{create_long_lived_token, HaToken};
use zerolab_core::http::Curl;

fn main() {
    let get = |k: &str| std::env::var(k).unwrap_or_default();
    let otp = get("ZL_OTP");
    let otp = (!otp.is_empty()).then_some(otp);
    match create_long_lived_token(&get("ZL_ADDR"), &get("ZL_USER"), &get("ZL_PASS"), otp.as_deref(), "ZeroLab test", true, &Curl) {
        HaToken::Done(t) => println!("OK: token created ({} characters). Delete it in Profile > Security when done.", t.len()),
        HaToken::NeedOtp => println!("two-factor code needed: set ZL_OTP"),
        HaToken::Failed(e) => println!("FAILED: {e}"),
    }
}
