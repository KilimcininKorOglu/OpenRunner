use std::time::Duration;

use super::*;

/// Long enough for a ready future to finish on the current thread.
const SETTLE: Duration = Duration::from_millis(50);

#[tokio::test]
async fn the_slots_are_full_once_the_limit_is_taken_and_free_again_after() {
    let slots = Slots::new(2);
    let full = slots.full();
    assert!(!*full.borrow());
    let first = slots.take().await.unwrap();
    assert!(!*full.borrow());
    let second = slots.take().await.unwrap();
    assert!(*full.borrow());
    drop(first);
    assert!(!*full.borrow());
    drop(second);
    assert!(!*full.borrow());
}

#[test]
fn a_limit_above_what_the_semaphore_holds_is_cut_to_its_most() {
    // Semaphore::new panics above Semaphore::MAX_PERMITS.
    let slots = Slots::new(usize::MAX);
    assert!(!*slots.full().borrow());
    assert_eq!(slots.permits.available_permits(), Semaphore::MAX_PERMITS);
}

#[tokio::test]
async fn a_job_beyond_the_limit_waits_until_a_slot_is_free() {
    let slots = Slots::new(1);
    let held = slots.take().await.unwrap();
    let waiting = tokio::time::timeout(SETTLE, slots.take()).await;
    assert!(waiting.is_err(), "a second slot was taken past the limit");
    drop(held);
    let taken = tokio::time::timeout(SETTLE, slots.take()).await;
    assert!(taken.is_ok(), "the freed slot was not taken");
}

#[tokio::test]
async fn a_slot_freed_while_a_job_waits_keeps_the_slots_full() {
    let slots = Slots::new(1);
    let mut full = slots.full();
    let held = slots.take().await.unwrap();
    full.borrow_and_update();
    let waiter = slots.take();
    tokio::pin!(waiter);
    assert!(
        tokio::time::timeout(SETTLE, &mut waiter).await.is_err(),
        "the waiter took a slot past the limit"
    );
    drop(held);
    let taken = waiter.await.unwrap();
    // The idle registrations keep polling as Busy: no change was sent.
    assert!(!full.has_changed().unwrap());
    assert!(*full.borrow());
    drop(taken);
    assert!(full.has_changed().unwrap());
    assert!(!*full.borrow_and_update());
}

#[tokio::test]
async fn a_job_that_stops_waiting_after_a_slot_went_to_it_frees_the_slots() {
    let slots = Slots::new(1);
    let full = slots.full();
    let held = slots.take().await.unwrap();
    let mut waiter = Box::pin(slots.take());
    assert!(tokio::time::timeout(SETTLE, &mut waiter).await.is_err());
    // The freed slot goes to the waiter, which is cancelled before it runs
    // again; tokio gives the slot back to the semaphore.
    drop(held);
    drop(waiter);
    assert_eq!(slots.permits.available_permits(), 1);
    assert!(!*full.borrow(), "no job runs, yet the slots stay full");
}

#[tokio::test]
async fn the_jobs_that_wait_get_the_slots_in_the_order_they_asked() {
    let slots = Slots::new(1);
    let held = slots.take().await.unwrap();
    let first = slots.take();
    let second = slots.take();
    tokio::pin!(first, second);
    // Both ask, the first one first.
    assert!(tokio::time::timeout(SETTLE, &mut first).await.is_err());
    assert!(tokio::time::timeout(SETTLE, &mut second).await.is_err());
    drop(held);
    assert!(
        tokio::time::timeout(SETTLE, &mut second).await.is_err(),
        "the later job took the slot first"
    );
    let taken = first.await.unwrap();
    drop(taken);
    assert!(tokio::time::timeout(SETTLE, second).await.is_ok());
}
