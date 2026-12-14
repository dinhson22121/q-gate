use std::sync::{Arc, Mutex, PoisonError};

use super::AllowlistSink;

pub struct PublishAllowlist {
    sink: Arc<dyn AllowlistSink>,
    published: Mutex<Option<Vec<String>>>,
}

impl PublishAllowlist {
    pub fn new(sink: Arc<dyn AllowlistSink>) -> Self {
        Self { sink, published: Mutex::new(None) }
    }

    pub fn execute(&self, hosts: &[String]) -> std::io::Result<bool> {
        let mut published = self.published.lock().unwrap_or_else(PoisonError::into_inner);
        if published.as_deref() == Some(hosts) {
            return Ok(false);
        }
        self.sink.publish(hosts)?;
        *published = Some(hosts.to_vec());
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Sink {
        fail: Mutex<bool>,
        written: Mutex<Vec<Vec<String>>>,
    }
    impl AllowlistSink for Sink {
        fn publish(&self, hosts: &[String]) -> std::io::Result<()> {
            if *self.fail.lock().unwrap() {
                return Err(std::io::Error::other("read-only"));
            }
            self.written.lock().unwrap().push(hosts.to_vec());
            Ok(())
        }
    }

    #[test]
    fn publishes_once_per_change_and_retries_after_a_failure() {
        let sink = Arc::new(Sink::default());
        let publish = PublishAllowlist::new(sink.clone());
        let hosts = vec!["a.com".to_string()];
        *sink.fail.lock().unwrap() = true;
        assert!(publish.execute(&hosts).is_err());
        *sink.fail.lock().unwrap() = false;
        assert!(publish.execute(&hosts).unwrap());
        assert!(!publish.execute(&hosts).unwrap());
        assert!(publish.execute(&[]).unwrap());
        assert_eq!(*sink.written.lock().unwrap(), [hosts, Vec::new()]);
    }
}
