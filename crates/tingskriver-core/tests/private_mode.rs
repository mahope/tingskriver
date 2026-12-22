//! Private mode pauses delivery without becoming part of the saved policy.
//! Alone in its binary, since it flips the process-wide switch.
use std::sync::Arc;
use tingskriver_core::delivery::{Delivery, Policy};
use tingskriver_core::privacy::private_mode;
use tingskriver_core::providers::secrets::MemoryKeyStore;

#[tokio::test]
async fn private_mode_blocks_delivery_but_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let delivery = Delivery::open(dir.path(), Arc::new(MemoryKeyStore::default()))
        .await
        .unwrap();
    let open = Policy {
        local_only: false,
        private: false,
        ..Policy::default()
    };
    delivery.set_policy(open).await.unwrap();
    assert!(delivery.check_policy().await.is_ok());

    private_mode::global().enable(0);
    assert!(delivery.check_policy().await.is_err());
    assert!(!delivery.policy().await.unwrap().private);

    private_mode::global().disable();
    assert!(delivery.check_policy().await.is_ok());
}
