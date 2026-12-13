use super::*;
use desk_proto::v1::{KeyEvent, input_event::Event::*};

fn event(event: desk_proto::v1::input_event::Event) -> InputEvent {
    InputEvent {
        desktop_epoch: 1,
        event: Some(event),
    }
}

#[test]
fn invalid_events_are_rejected_before_any_native_operation() {
    for event in [
        MouseMove(desk_proto::v1::MouseMove {
            x: 0.0,
            y: f32::NAN,
        }),
        MouseButton(desk_proto::v1::MouseButton {
            button: 4,
            down: true,
        }),
        MouseWheel(desk_proto::v1::MouseWheel {
            dx: f32::INFINITY,
            dy: 0.0,
        }),
        MouseWheel(desk_proto::v1::MouseWheel { dx: 1e8, dy: 0.0 }),
        Key(KeyEvent {
            usb_hid_usage: 0x10004,
            down: true,
        }),
    ] {
        assert!(parse(&self::event(event)).is_err())
    }
    assert!(parse(&InputEvent::default()).is_err());
}

#[test]
fn cleanup_releases_only_successful_unmatched_presses_in_reverse_order() {
    let mut held = Held::default();
    let a = Control::Key(11);
    let b = Control::Button(1);
    let c = Control::Key(12);
    for (key, down) in [(a, true), (a, true), (c, true), (b, true), (c, false)] {
        held.send(Action::Toggle(key, down), |_, _| Ok(())).unwrap();
    }
    assert!(
        held.send(Action::Toggle(c, true), |_, _| anyhow::bail!("failure"))
            .is_err()
    );
    let mut released = vec![];
    for _ in 0..2 {
        held.release(|action, _| {
            released.push(action);
            Ok(())
        });
    }
    assert_eq!(
        released,
        vec![Action::Toggle(b, false), Action::Toggle(a, false)]
    );
}
