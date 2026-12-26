use super::*;
use std::collections::VecDeque;

pub(super) fn ip_key(ip: Option<IpAddr>) -> String {
    match ip.map(|i| i.to_canonical()) {
        None => "unknown".into(),
        Some(IpAddr::V4(ip)) => ip.to_string(),
        Some(IpAddr::V6(ip)) => {
            let [a, b, c, d, ..] = ip.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
    }
}
#[derive(Default)]
pub(super) struct Budgets {
    pub login: Bucket<1000, 20>,
    pub poll: Bucket<1000, 600>,
    pub transaction: Bucket<2000, 60>,
    pub pair: Bucket<1000, 20>,
}
#[derive(Default)]
pub(super) struct Bucket<const CAP: usize, const MAX: usize>(Mutex<VecDeque<(String, i64, usize)>>);
impl<const CAP: usize, const MAX: usize> Bucket<CAP, MAX> {
    pub async fn take(&self, key: String, message: &'static str) -> Result<()> {
        let mut q = self.0.lock().await;
        let at = now();
        q.retain(|(_, start, _)| (0..=60_000).contains(&(at - start)));
        if let Some(i) = q.iter().position(|b| b.0 == key) {
            if q[i].2 >= MAX {
                return Err(error(429, message));
            }
            let (_, start, n) = q.remove(i).ok_or(CoreError::Busy)?;
            q.push_back((key, start, n + 1));
        } else {
            if q.len() >= CAP {
                q.pop_front();
            }
            q.push_back((key, at, 1))
        }
        Ok(())
    }
}
impl Budgets {
    pub async fn poll_id(&self, id: &str) -> Result<()> {
        if provider::word(id, 8, 100) {
            self.transaction
                .take(hash(id), "轮询请求过多，请稍后重试")
                .await?
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn independent_bounded_lru_and_canonical_ips() {
        let b = Budgets::default();
        assert_eq!(
            ip_key(Some("::ffff:192.0.2.4".parse().unwrap())),
            "192.0.2.4"
        );
        let a = ip_key(Some("2001:db8:1234:1::1".parse().unwrap()));
        assert_eq!(a, ip_key(Some("2001:db8:1234:1::fff".parse().unwrap())));
        for i in 0..20 {
            b.login.take(a.clone(), "test").await.unwrap();
            b.poll_id(&format!("bad/{i:08}")).await.unwrap();
        }
        assert!(b.transaction.0.lock().await.is_empty());
        for i in 0..2010 {
            b.poll_id(&format!("txn_{i:08}")).await.unwrap();
        }
        assert_eq!(b.transaction.0.lock().await.len(), 2000);
        b.poll.take(a.clone(), "test").await.unwrap();
        assert!(b.login.take(a.clone(), "test").await.is_err());
        for i in 0..1000 {
            b.login.take(i.to_string(), "test").await.unwrap();
        }
        b.login.take(a, "test").await.unwrap();
        assert_eq!(b.login.0.lock().await.len(), 1000);
    }
}
