use super::*;
use crate::libraries::language::repository::tests::{archive, install_spec, operation_context};
use crate::plugins::core::python::native::extract::install_test_read_hook;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::Duration;

#[tokio::test(flavor = "current_thread")]
async fn r06_extract_read_does_not_block_runtime_cancellation() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let context = operation_context(&root, true, Duration::from_secs(10));
    let bytes = archive("3.15.0");
    let spec = install_spec(&bytes);
    let path = context
        .requested_data_root()
        .join("languages")
        .join(spec.key().filename())
        .join("payload");
    let ready = Arc::new(tokio::sync::Notify::new());
    let observed = Arc::new(AtomicUsize::new(0));
    let (permit, receive) = mpsc::channel();
    let receive = Mutex::new(receive);
    let notification = ready.clone();
    let count = observed.clone();
    let _hook = install_test_read_hook(
        path,
        Arc::new(move |bytes| {
            if count.fetch_add(bytes, Ordering::SeqCst) == 0 {
                notification.notify_one();
                receive
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .map_err(|_| {
                        std::io::Error::other(
                            "runtime could not schedule cancellation during extraction",
                        )
                    })?;
            }
            Ok(())
        }),
    );
    let preparing = prepare_language(&spec, &context, || async {
        NativeArchive::from_reader(
            bytes.as_slice(),
            spec.plan().filename(),
            1024 * 1024,
            context.requested_cache_root(),
        )
    });
    let cancelling = async {
        ready.notified().await;
        context.cancellation_token().cancel();
        let _ = permit.send(());
    };
    let (result, ()) = tokio::join!(preparing, cancelling);
    assert!(
        observed.load(Ordering::SeqCst) > 0,
        "the actual compressed archive must have been read"
    );
    let error = result.err().expect("cancelled extraction must fail");
    assert!(
        format!("{error:#}").contains("cancelled"),
        "cancellation must be scheduled while extraction is in progress: {error:#}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn r06_dropping_preparation_cancels_its_inflight_work() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let context = operation_context(&root, true, Duration::from_secs(10));
    let bytes = archive("3.15.0");
    let spec = install_spec(&bytes);
    let started = Arc::new(tokio::sync::Notify::new());
    let ready = started.clone();
    let operation = context.clone();
    let task = tokio::spawn(async move {
        prepare_language(&spec, &operation, || async move {
            ready.notify_one();
            std::future::pending::<Result<NativeArchive>>().await
        })
        .await
    });
    started.notified().await;
    task.abort();
    let _ = task.await;
    assert!(
        context.cancellation_token().is_cancelled(),
        "dropping an active preparation must revoke workers sharing its context"
    );
}
