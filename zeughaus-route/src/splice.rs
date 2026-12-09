use tokio::io::AsyncWriteExt;

use crate::Duplex;

/// Copies `a`'s reads into `b`'s writes and back, until both directions
/// ended. The end of one side's reads finishes the other side's writes; an
/// error in either direction drops both streams, which cancels them, so a
/// cancel on one hop reaches the next.
pub async fn splice(a: Duplex, b: Duplex) {
    let Duplex {
        to: mut a_to,
        from: mut a_from,
    } = a;
    let Duplex {
        to: mut b_to,
        from: mut b_from,
    } = b;
    let forth = async {
        tokio::io::copy(&mut a_from, &mut b_to).await?;
        b_to.shutdown().await
    };
    let back = async {
        tokio::io::copy(&mut b_from, &mut a_to).await?;
        a_to.shutdown().await
    };
    let _ = tokio::try_join!(forth, back);
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn both_directions_flow_and_an_end_carries_over() {
        let (a, a_far) = tokio::io::duplex(64);
        let (b, b_far) = tokio::io::duplex(64);
        let (a_r, a_w) = tokio::io::split(a);
        let (b_r, b_w) = tokio::io::split(b);
        let task = tokio::spawn(splice(Duplex::new(a_w, a_r), Duplex::new(b_w, b_r)));
        let (mut a_far_r, mut a_far_w) = tokio::io::split(a_far);
        let (mut b_far_r, mut b_far_w) = tokio::io::split(b_far);
        a_far_w.write_all(b"ping").await.unwrap();
        a_far_w.shutdown().await.unwrap();
        let mut got = Vec::new();
        b_far_r.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"ping");
        b_far_w.write_all(b"pong").await.unwrap();
        b_far_w.shutdown().await.unwrap();
        let mut got = Vec::new();
        a_far_r.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"pong");
        task.await.unwrap();
    }
}
