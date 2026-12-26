use async_trait::async_trait;
use phone_connect_core::error::CoreResult;
use phone_connect_core::os::InputBackend;
use phone_connect_core::proto::{MouseButton, MouseButtonAction, PresentationCommand};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY, VK_B, VK_ESCAPE, VK_F5, VK_LEFT, VK_RIGHT,
    VK_SHIFT,
};

#[derive(Debug, Default)]
pub struct WindowsInputBackend;

impl WindowsInputBackend {
    pub fn new() -> Self {
        Self
    }

    fn send_inputs(inputs: &[INPUT]) {
        unsafe {
            SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up { KEYEVENTF_KEYUP } else { Default::default() },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
}

#[async_trait]
impl InputBackend for WindowsInputBackend {
    async fn move_mouse(&self, dx: f32, dy: f32) -> CoreResult<()> {
        let input = Self::mouse_input(dx.round() as i32, dy.round() as i32, 0, MOUSEEVENTF_MOVE);
        Self::send_inputs(&[input]);
        Ok(())
    }

    async fn mouse_button(&self, button: MouseButton, action: MouseButtonAction) -> CoreResult<()> {
        let (down_flag, up_flag) = match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            MouseButton::Unspecified => return Ok(()),
        };

        match action {
            MouseButtonAction::Down => Self::send_inputs(&[Self::mouse_input(0, 0, 0, down_flag)]),
            MouseButtonAction::Up => Self::send_inputs(&[Self::mouse_input(0, 0, 0, up_flag)]),
            MouseButtonAction::Click => Self::send_inputs(&[
                Self::mouse_input(0, 0, 0, down_flag),
                Self::mouse_input(0, 0, 0, up_flag),
            ]),
            MouseButtonAction::Unspecified => {}
        }
        Ok(())
    }

    async fn scroll(&self, dx: f32, dy: f32) -> CoreResult<()> {
        let mut batch = Vec::new();
        if dy.abs() > f32::EPSILON {
            let wheel_delta = (dy * 120.0).round() as i32 as u32;
            batch.push(Self::mouse_input(0, 0, wheel_delta, MOUSEEVENTF_WHEEL));
        }
        if dx.abs() > f32::EPSILON {
            let wheel_delta = (dx * 120.0).round() as i32 as u32;
            batch.push(Self::mouse_input(0, 0, wheel_delta, MOUSEEVENTF_HWHEEL));
        }
        if !batch.is_empty() {
            Self::send_inputs(&batch);
        }
        Ok(())
    }

    async fn presentation_command(&self, cmd: PresentationCommand) -> CoreResult<()> {
        match cmd {
            PresentationCommand::Next => {
                Self::send_inputs(&[Self::key_input(VK_RIGHT, false), Self::key_input(VK_RIGHT, true)]);
            }
            PresentationCommand::Prev => {
                Self::send_inputs(&[Self::key_input(VK_LEFT, false), Self::key_input(VK_LEFT, true)]);
            }
            PresentationCommand::Start => {
                Self::send_inputs(&[Self::key_input(VK_F5, false), Self::key_input(VK_F5, true)]);
            }
            PresentationCommand::StartCurrent => {
                Self::send_inputs(&[
                    Self::key_input(VK_SHIFT, false),
                    Self::key_input(VK_F5, false),
                    Self::key_input(VK_F5, true),
                    Self::key_input(VK_SHIFT, true),
                ]);
            }
            PresentationCommand::Exit => {
                Self::send_inputs(&[Self::key_input(VK_ESCAPE, false), Self::key_input(VK_ESCAPE, true)]);
            }
            PresentationCommand::BlackScreen => {
                Self::send_inputs(&[Self::key_input(VK_B, false), Self::key_input(VK_B, true)]);
            }
            PresentationCommand::Unspecified => {}
        }
        Ok(())
    }
}
