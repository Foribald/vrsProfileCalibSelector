//! WinMM joystick polling (`joyGetDevCapsW` / `joyGetPosEx`). **Owner: Agent B.**
//!
//! WinMM works without window focus, so buttons work while a game has focus. Scan slots 0..16.
//! Use a slot-reader trait so edge logic can be tested with a fake.
//! Real names come from `HKCU\System\CurrentControlSet\Control\MediaProperties\
//! PrivateProperties\Joystick\OEM\VID_xxxx&PID_xxxx` -> `OEMName`.
