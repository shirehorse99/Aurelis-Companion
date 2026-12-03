use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use async_trait::async_trait;
use crate::metrics;

/// Circuit breaker states
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

/// Configuration for the circuit breaker
#[derive(Debug, Clone)]
pub struct CircuitBreakerConfig {
    /// Number of failures before opening the circuit
    pub failure_threshold: u32,
    /// Time window for counting failures
    pub failure_window: Duration,
    /// Time to wait before attempting to close the circuit (half-open)
    pub reset_timeout: Duration,
    /// Number of successful calls needed in half-open to close
    pub success_threshold: u32,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            failure_window: Duration::from_secs(120), // 2 minutes
            reset_timeout: Duration::from_secs(300),  // 5 minutes
            success_threshold: 3,
        }
    }
}

/// Circuit breaker for protecting external services
pub struct CircuitBreaker {
    config: CircuitBreakerConfig,
    state: Arc<AtomicU32>, // 0=Closed, 1=Open, 2=HalfOpen
    failure_count: Arc<AtomicU32>,
    last_failure_time: Arc<AtomicU64>, // Unix timestamp
    success_count: Arc<AtomicU32>,
    name: String,
}

impl CircuitBreaker {
    pub fn new(name: impl Into<String>, config: CircuitBreakerConfig) -> Self {
        Self {
            config,
            state: Arc::new(AtomicU32::new(0)), // Closed
            failure_count: Arc::new(AtomicU32::new(0)),
            last_failure_time: Arc::new(AtomicU64::new(0)),
            success_count: Arc::new(AtomicU32::new(0)),
            name: name.into(),
        }
    }

    /// Check if the circuit allows a call
    pub fn can_execute(&self) -> bool {
        match self.state() {
            CircuitState::Closed => true,
            CircuitState::Open => {
                // Check if reset timeout has passed
                let last_failure = self.last_failure_time.load(Ordering::Relaxed);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                if now - last_failure >= self.config.reset_timeout.as_secs() {
                    // Transition to half-open
                    self.transition_to_half_open();
                    true
                } else {
                    false
                }
            }
            CircuitState::HalfOpen => true,
        }
    }

    /// Record a successful call
    pub fn record_success(&self) {
        match self.state() {
            CircuitState::Closed => {
                // Reset failure count on success
                self.failure_count.store(0, Ordering::Relaxed);
            }
            CircuitState::HalfOpen => {
                let successes = self.success_count.fetch_add(1, Ordering::Relaxed) + 1;
                if successes >= self.config.success_threshold {
                    // Close the circuit
                    self.transition_to_closed();
                }
            }
            CircuitState::Open => {}
        }
    }

    /// Record a failed call
    pub fn record_failure(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        self.last_failure_time.store(now, Ordering::Relaxed);
        let failures = self.failure_count.fetch_add(1, Ordering::Relaxed) + 1;

        if failures >= self.config.failure_threshold {
            self.transition_to_open();
        }
    }

    fn state(&self) -> CircuitState {
        match self.state.load(Ordering::Relaxed) {
            0 => CircuitState::Closed,
            1 => CircuitState::Open,
            2 => CircuitState::HalfOpen,
            _ => CircuitState::Closed,
        }
    }

    fn transition_to_open(&self) {
        let was_closed = self.state.compare_exchange(0, 1, Ordering::SeqCst, Ordering::Relaxed).is_ok();
        if was_closed {
            tracing::warn!(circuit = %self.name, "Circuit breaker OPENED");
            metrics::inc_circuit_breaker_open();
        }
    }

    fn transition_to_half_open(&self) {
        self.state.store(2, Ordering::SeqCst);
        self.success_count.store(0, Ordering::Relaxed);
        tracing::info!(circuit = %self.name, "Circuit breaker HALF-OPEN");
    }

    fn transition_to_closed(&self) {
        self.state.store(0, Ordering::SeqCst);
        self.failure_count.store(0, Ordering::Relaxed);
        self.success_count.store(0, Ordering::Relaxed);
        tracing::info!(circuit = %self.name, "Circuit breaker CLOSED");
    }

    /// Get current state for monitoring
    pub fn current_state(&self) -> CircuitState {
        self.state()
    }

    /// Get failure count for monitoring
    pub fn failure_count(&self) -> u32 {
        self.failure_count.load(Ordering::Relaxed)
    }
}

/// A wrapper that applies circuit breaker logic to an async function
pub struct CircuitBreakerWrapper<F, Fut> {
    breaker: Arc<CircuitBreaker>,
    inner: F,
    _phantom: std::marker::PhantomData<Fut>,
}

impl<F, Fut> CircuitBreakerWrapper<F, Fut>
where
    F: Fn() -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<(), String>> + Send,
{
    pub fn new(breaker: Arc<CircuitBreaker>, inner: F) -> Self {
        Self {
            breaker,
            inner,
            _phantom: std::marker::PhantomData,
        }
    }

    pub async fn call(&self) -> Result<(), String> {
        if !self.breaker.can_execute() {
            return Err(format!("Circuit breaker '{}' is open", self.breaker.name));
        }

        let result = (self.inner)().await;

        match &result {
            Ok(_) => self.breaker.record_success(),
            Err(_) => self.breaker.record_failure(),
        }

        result
    }
}

/// Registry for managing multiple circuit breakers
pub struct CircuitBreakerRegistry {
    breakers: std::sync::Mutex<std::collections::HashMap<String, Arc<CircuitBreaker>>>,
}

impl CircuitBreakerRegistry {
    pub fn new() -> Self {
        Self {
            breakers: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    pub fn get_or_create(&self, name: &str, config: CircuitBreakerConfig) -> Arc<CircuitBreaker> {
        let mut breakers = self.breakers.lock().unwrap();
        breakers
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(CircuitBreaker::new(name, config)))
            .clone()
    }

    pub fn get(&self, name: &str) -> Option<Arc<CircuitBreaker>> {
        let breakers = self.breakers.lock().unwrap();
        breakers.get(name).cloned()
    }

    pub fn all_states(&self) -> Vec<(String, CircuitState)> {
        let breakers = self.breakers.lock().unwrap();
        breakers
            .iter()
            .map(|(name, cb)| (name.clone(), cb.current_state()))
            .collect()
    }
}

impl Default for CircuitBreakerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn test_circuit_breaker_opens_after_threshold() {
        let config = CircuitBreakerConfig {
            failure_threshold: 3,
            failure_window: Duration::from_secs(60),
            reset_timeout: Duration::from_secs(1),
            success_threshold: 2,
        };
        let breaker = CircuitBreaker::new("test", config);

        // Record failures up to threshold
        for _ in 0..3 {
            breaker.record_failure();
        }

        assert_eq!(breaker.current_state(), CircuitState::Open);
        assert!(!breaker.can_execute());
    }

    #[tokio::test]
    async fn test_circuit_breaker_half_open_after_timeout() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            failure_window: Duration::from_secs(60),
            reset_timeout: Duration::from_millis(100),
            success_threshold: 2,
        };
        let breaker = CircuitBreaker::new("test", config);

        // Open the circuit
        breaker.record_failure();
        breaker.record_failure();
        assert_eq!(breaker.current_state(), CircuitState::Open);

        // Wait for reset timeout
        tokio::time::sleep(Duration::from_millis(150)).await;

        // Should transition to half-open
        assert!(breaker.can_execute());
        assert_eq!(breaker.current_state(), CircuitState::HalfOpen);
    }

    #[tokio::test]
    async fn test_circuit_breaker_closes_after_successes() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            failure_window: Duration::from_secs(60),
            reset_timeout: Duration::from_millis(100),
            success_threshold: 2,
        };
        let breaker = CircuitBreaker::new("test", config);

        // Open the circuit
        breaker.record_failure();
        breaker.record_failure();

        // Wait for reset timeout
        tokio::time::sleep(Duration::from_millis(150)).await;

        // Transition to half-open
        assert!(breaker.can_execute());

        // Record successes
        breaker.record_success();
        assert_eq!(breaker.current_state(), CircuitState::HalfOpen);

        breaker.record_success();
        assert_eq!(breaker.current_state(), CircuitState::Closed);
    }
}