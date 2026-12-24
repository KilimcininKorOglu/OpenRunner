use super::{Listed, ending_order, short_name};

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn listed(relations: &[(u32, u32)]) -> Vec<Listed> {
    relations
        .iter()
        .map(|&(pid, parent)| Listed {
            pid,
            parent,
            name: String::new(),
        })
        .collect()
}

fn place(order: &[u32], pid: u32) -> usize {
    order.iter().position(|found| *found == pid).unwrap()
}

#[test]
fn short_name_drops_the_directories_and_the_exe_ending() {
    assert_eq!(short_name(&units("C:\\tools\\node.exe")), "node");
    assert_eq!(short_name(&units("pwsh.EXE")), "pwsh");
    assert_eq!(short_name(&units("System")), "System");
}

#[test]
fn short_name_keeps_every_other_ending() {
    assert_eq!(short_name(&units("build.cmd")), "build.cmd");
    assert_eq!(short_name(&units("a.exe.bak")), "a.exe.bak");
    assert_eq!(short_name(&units("exe")), "exe");
    assert_eq!(short_name(&units(".exe")), "");
    assert_eq!(short_name(&units("\u{e7}.exe")), "\u{e7}");
}

#[test]
fn short_name_ends_at_the_first_zero() {
    let mut file = units("git.exe");
    file.push(0);
    file.extend(units("left over.exe"));
    assert_eq!(short_name(&file), "git");
    assert_eq!(short_name(&[]), "");
}

#[test]
fn ending_order_has_each_process_after_the_ones_it_started() {
    let listed = listed(&[(10, 1), (11, 10), (12, 10), (13, 11), (20, 1), (21, 20)]);
    let order = ending_order(10, &listed);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [10, 11, 12, 13]);
    assert_eq!(order.last(), Some(&10));
    assert!(place(&order, 13) < place(&order, 11));
}

#[test]
fn ending_order_of_a_process_without_children_is_the_process() {
    assert_eq!(ending_order(7, &listed(&[(8, 1)])), [7]);
    assert_eq!(ending_order(7, &[]), [7]);
}

#[test]
fn ending_order_ends_when_the_ids_make_a_circle() {
    // The parent of 10 ended, and a process below 10 got its id.
    let circle = listed(&[(10, 30), (20, 10), (30, 20)]);
    let order = ending_order(10, &circle);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [10, 20, 30]);
    assert_eq!(order.last(), Some(&10));
    // A process that is its own parent.
    assert_eq!(ending_order(0, &listed(&[(0, 0), (4, 0)])), [4, 0]);
}
