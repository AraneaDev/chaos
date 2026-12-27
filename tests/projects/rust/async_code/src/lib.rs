//! Functions that wait, with a small executor of their own.

use std::future::Future;
use std::pin::{pin, Pin};
use std::task::{Context, Poll, Waker};

/// Asks again until there is an answer.
pub fn run<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

/// Is ready the second time.
struct Later(bool);

impl Future for Later {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        context.waker().wake_by_ref();
        Poll::Pending
    }
}

pub async fn price(count: u32) -> u32 {
    Later(false).await;
    count * 4
}

pub async fn total(counts: &[u32]) -> Result<u32, String> {
    let mut sum = 0;
    for count in counts {
        sum += price(*count).await;
    }
    if sum > 100 {
        return Err("too much".to_string());
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price() {
        assert_eq!(run(price(3)), 12);
    }

    #[test]
    fn a_total() {
        assert_eq!(run(total(&[3, 2])), Ok(20));
        assert!(run(total(&[30])).is_err());
    }
}
