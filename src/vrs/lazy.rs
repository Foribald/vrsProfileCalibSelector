//! A backend that creates the real one on demand (Phase 2, Lead).
//!
//! The worker retries `connect()` every 10 s while the wheel base is missing. With the real SDK,
//! "missing" also covers "the Config Tool is not installed yet" or "its SDK cannot be loaded".
//! This wrapper retries creating the real backend inside `connect()`, so installing the Config
//! Tool or fixing its path in the settings heals without restarting the app. The error is logged
//! once per distinct message, not every 10 s.

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{CalibrationValues, ProfileList};

type Factory = Box<dyn FnMut() -> Result<Box<dyn WheelbaseBackend>, String> + Send>;

pub struct LazyBackend {
    make: Factory,
    inner: Option<Box<dyn WheelbaseBackend>>,
    last_error: Option<String>,
}

impl LazyBackend {
    pub fn new(make: Factory) -> Self {
        Self {
            make,
            inner: None,
            last_error: None,
        }
    }

    fn inner(&mut self) -> Result<&mut (dyn WheelbaseBackend + 'static), VrsError> {
        match self.inner.as_mut() {
            Some(b) => Ok(b.as_mut()),
            None => Err(VrsError::NotConnected),
        }
    }
}

impl WheelbaseBackend for LazyBackend {
    fn connect(&mut self) -> Result<(), VrsError> {
        if self.inner.is_none() {
            match (self.make)() {
                Ok(backend) => {
                    self.inner = Some(backend);
                    self.last_error = None;
                }
                Err(msg) => {
                    if self.last_error.as_deref() != Some(msg.as_str()) {
                        tracing::error!("VRS SDK unavailable: {msg}");
                        self.last_error = Some(msg.clone());
                    }
                    return Err(VrsError::Sdk(msg));
                }
            }
        }
        self.inner()?.connect()
    }

    fn is_connected(&self) -> bool {
        self.inner.as_ref().is_some_and(|b| b.is_connected())
    }

    fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
        self.inner()?.list_profiles()
    }

    fn apply_profile(&mut self, name: &str) -> Result<(), VrsError> {
        self.inner()?.apply_profile(name)
    }

    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
        self.inner()?.list_calibration_profiles()
    }

    fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
        self.inner()?.read_calibration()
    }

    fn write_calibration(&mut self, values: &CalibrationValues) -> Result<(), VrsError> {
        self.inner()?.write_calibration(values)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };

    use super::*;
    use crate::vrs::mock::MockBackend;

    fn flaky(fail_times: u32, calls: Arc<AtomicU32>) -> LazyBackend {
        LazyBackend::new(Box::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) < fail_times {
                Err("Config Tool not found".to_string())
            } else {
                Ok(Box::new(MockBackend::default()) as Box<dyn WheelbaseBackend>)
            }
        }))
    }

    #[test]
    fn unavailable_until_the_factory_succeeds() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut b = flaky(2, calls.clone());
        assert!(!b.is_connected());
        assert!(matches!(b.list_profiles(), Err(VrsError::NotConnected)));
        assert!(matches!(b.connect(), Err(VrsError::Sdk(m)) if m.contains("not found")));
        assert!(b.connect().is_err());
        assert!(b.connect().is_ok(), "third attempt succeeds");
        assert!(b.is_connected());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn delegates_once_created_and_does_not_recreate() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut b = flaky(0, calls.clone());
        b.connect().unwrap();
        assert_eq!(b.list_profiles().unwrap().names.len(), 6);
        assert_eq!(b.list_calibration_profiles().unwrap().names.len(), 3);
        b.apply_profile("Rally").unwrap();
        assert_eq!(b.read_calibration().unwrap().rotation_deg, Some(720));
        b.write_calibration(&CalibrationValues {
            calibration_profile: Some("GT rim".into()),
            rotation_deg: Some(300),
        })
        .unwrap();
        b.connect().unwrap(); // reconnect reuses the same inner backend
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
