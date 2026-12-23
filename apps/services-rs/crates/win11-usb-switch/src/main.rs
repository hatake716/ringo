//! 特権 USB 切替ヘルパー (`sudo -n` から引数なしで呼ばれる)。
//! 標準入力から 1 件の JSON 要求を受け取り、自前のインベントリと照合した上で
//! libvirt の win11 ドメインへ適用する。

use std::env;
use std::io::{self, Read};
use std::process::ExitCode;
use win11_libvirt::usb::{parse_request, set_attached_direct};

const MAX_STDIN_BYTES: u64 = 1 << 20;

fn validate_and_apply<R: Read>(
    arg_count: usize,
    stdin: R,
    apply: impl FnOnce(&win11_libvirt::usb::Device, bool) -> Result<(), String>,
) -> ExitCode {
    if arg_count != 1 {
        eprintln!("USB の切り替え要求を読み取れません");
        return ExitCode::from(2);
    }

    let mut buf = String::new();
    if stdin.take(MAX_STDIN_BYTES).read_to_string(&mut buf).is_err() {
        eprintln!("USB の切り替え要求を読み取れません");
        return ExitCode::from(2);
    }

    let (selected, wanted) = match parse_request(&buf) {
        Ok(pair) => pair,
        Err(_) => {
            eprintln!("USB の切り替え要求を読み取れません");
            return ExitCode::from(2);
        }
    };

    if let Err(err) = apply(&selected, wanted) {
        eprintln!("{}", err.replace('\n', " "));
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    validate_and_apply(env::args_os().len(), io::stdin(), |selected, wanted| {
        set_attached_direct(selected, wanted)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use win11_libvirt::usb::{Device, HelperRequest};

    fn sample_device() -> Device {
        Device {
            port: "1-2".into(),
            bus: 1,
            address: 11,
            vendor: "045e".into(),
            product: "1234".into(),
            inode: 42,
            name: "Same model".into(),
            sensitive: false,
            blocked: String::new(),
            attached: false,
            xml: String::new(),
            guest_id: String::new(),
        }
    }

    #[test]
    fn rejects_cli_arguments_and_malformed_json_with_exit_2() {
        let good = serde_json::to_string(&HelperRequest {
            device: sample_device(),
            wanted: true,
        })
        .unwrap();
        assert_eq!(
            validate_and_apply(2, good.as_bytes(), |_, _| Ok(())),
            ExitCode::from(2)
        );

        let dev_val = serde_json::to_value(sample_device()).unwrap();
        let mut extra_req = serde_json::json!({ "device": dev_val, "wanted": true });
        extra_req["domain"] = serde_json::json!("other");

        let mut wrong_type_dev = dev_val.clone();
        wrong_type_dev["bus"] = serde_json::json!("1");

        let mut bool_as_int = dev_val.clone();
        bool_as_int["address"] = serde_json::json!(true);

        let mut unknown_dev_field = dev_val;
        unknown_dev_field["uri"] = serde_json::json!("qemu+ssh://x/system");

        for bad in [
            "{".to_string(),
            "[]".to_string(),
            extra_req.to_string(),
            serde_json::json!({ "device": wrong_type_dev, "wanted": true }).to_string(),
            serde_json::json!({ "device": bool_as_int, "wanted": true }).to_string(),
            serde_json::json!({ "device": unknown_dev_field, "wanted": true }).to_string(),
            serde_json::json!({ "device": sample_device(), "wanted": 1 }).to_string(),
        ] {
            assert_eq!(
                validate_and_apply(1, bad.as_bytes(), |_, _| panic!("must not apply")),
                ExitCode::from(2),
                "{bad}"
            );
        }
    }

    #[test]
    fn propagates_apply_error_with_exit_1() {
        let good = serde_json::to_string(&HelperRequest {
            device: sample_device(),
            wanted: true,
        })
        .unwrap();
        assert_eq!(
            validate_and_apply(1, good.as_bytes(), |_, _| Err("選び直してください".into())),
            ExitCode::from(1)
        );
        assert_eq!(
            validate_and_apply(1, good.as_bytes(), |_, _| Ok(())),
            ExitCode::SUCCESS
        );
    }
}
