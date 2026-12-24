//! The owner picks the repositories of the GitHub App. A picked repository
//! gets a registration named after the machine and the repository, and a
//! registration that was opened in this way is closed when its repository is
//! picked no more. Nothing else is ever closed: a registration that somebody
//! added, a read that failed, a list that only looked shorter.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::UNIX_EPOCH;

use openrunner_testkit::TlsMock;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate, Times};

use super::*;
use crate::github_app::tests::connect_example;
use crate::password::tests::Console;

const MACHINE: &str = "example-host";
const REPO_A: &str = "https://github.com/example-owner/repo-a";
const REPO_B: &str = "https://github.com/example-owner/repo-b";

const FAST: Pace = Pace {
    first: Duration::ZERO,
    interval: Duration::from_hours(1),
    between: Duration::from_millis(1),
    tries: 3,
};

fn urls(texts: &[&str]) -> Vec<GitHubUrl> {
    let parsed = texts.iter().map(|text| GitHubUrl::parse(text));
    parsed.collect::<Result<_, _>>().unwrap()
}

fn local(name: &str, url: &str, id: u64) -> Local {
    Local {
        name: name.to_owned(),
        known: Some((url.to_owned(), id)),
    }
}

fn mark(name: &str, url: &str, agent_id: u64) -> Mark {
    Mark {
        name: name.to_owned(),
        url: url.to_owned(),
        agent_id,
        closed: false,
    }
}

/// `mark` after its registration was closed here.
fn closed(mark: Mark) -> Mark {
    Mark {
        closed: true,
        ..mark
    }
}

/// The address, the name and the number of the one on GitHub that is taken
/// over.
fn names(adds: &[Addition]) -> Vec<(&str, &str, Option<u64>)> {
    adds.iter()
        .map(|add| (add.url.as_str(), add.name.as_str(), add.replace))
        .collect()
}

#[test]
fn a_picked_repository_without_a_registration_gets_one_with_the_name_of_the_machine() {
    let plan = plan(MACHINE, &urls(&[REPO_A, REPO_B]), &[], &[]);
    // Nothing was closed here, so a registration of this name that GitHub
    // lists is the one of another machine and stays.
    let expected = [
        (REPO_A, "example-host-repo-a", None),
        (REPO_B, "example-host-repo-b", None),
    ];
    assert_eq!(names(&plan.adds), expected);
    assert_eq!((plan.closes, plan.taken), (vec![], vec![]));
}

#[test]
fn only_a_name_that_was_closed_here_for_the_same_repository_is_taken_over_on_github() {
    let ours = closed(mark("example-host-repo-a", REPO_A, 7));
    let plan_of = |local: &[Local], marks: &[Mark]| plan(MACHINE, &urls(&[REPO_A]), local, marks);

    // Only the one with the number that was closed: another machine may
    // have the name on GitHub by now.
    let plan = plan_of(&[], std::slice::from_ref(&ours));
    let taken_over = [(REPO_A, "example-host-repo-a", Some(7))];
    assert_eq!(names(&plan.adds), taken_over);
    // The mark stays until the registration is there again.
    assert_eq!((plan.kept, plan.closes), (vec![ours.clone()], vec![]));

    // A mark of another repository under this name gives no right to it.
    let other = closed(mark("example-host-repo-a", REPO_B, 7));
    let plan = plan_of(&[], &[other]);
    assert_eq!(names(&plan.adds), [(REPO_A, "example-host-repo-a", None)]);

    // Somebody added a registration under the name: it is theirs, the mark
    // goes and nothing is closed or added.
    let theirs = local("example-host-repo-a", REPO_B, 9);
    let plan = plan_of(&[theirs], &[ours]);
    assert_eq!(
        (plan.kept, plan.closes, plan.adds),
        (vec![], vec![], vec![])
    );
    assert_eq!(plan.taken, ["example-host-repo-a"]);
}

#[test]
fn a_repository_that_has_any_registration_here_gets_no_second_one() {
    // Somebody added it under a name of their own, and GitHub wrote the
    // address in another case.
    let by_hand = local("my-own-name", "https://github.com/Example-Owner/Repo-A/", 4);
    let plan = plan(MACHINE, &urls(&[REPO_A, REPO_B]), &[by_hand], &[]);
    assert_eq!(names(&plan.adds), [(REPO_B, "example-host-repo-b", None)]);
    assert_eq!(plan.closes, []);
}

#[test]
fn only_a_registration_that_was_opened_here_is_closed_when_its_repository_is_picked_no_more() {
    let opened = mark("example-host-repo-a", REPO_A, 7);
    let locals = [
        local("example-host-repo-a", REPO_A, 7),
        local("by-hand", REPO_B, 8),
    ];
    let plan = plan(MACHINE, &[], &locals, std::slice::from_ref(&opened));
    assert_eq!(plan.closes, std::slice::from_ref(&opened));
    assert_eq!(plan.kept, [opened]);
    assert_eq!(plan.adds, []);
}

#[test]
fn a_registration_that_somebody_added_later_under_the_same_name_is_not_closed() {
    let opened = mark("example-host-repo-a", REPO_A, 7);
    for theirs in [
        // Removed and added again by hand: GitHub gave it another number.
        local("example-host-repo-a", REPO_A, 8),
        // The name leads to another repository now.
        local("example-host-repo-a", REPO_B, 7),
    ] {
        let plan = plan(MACHINE, &[], &[theirs], std::slice::from_ref(&opened));
        assert_eq!((plan.closes, plan.kept), (vec![], vec![]));
    }
    // The registration is gone: its mark goes too, and nothing is closed.
    let plan = plan(MACHINE, &[], &[], std::slice::from_ref(&opened));
    assert_eq!((plan.closes, plan.kept), (vec![], vec![]));
}

#[test]
fn a_registration_that_cannot_be_read_is_not_closed_and_stops_new_ones() {
    let opened = mark("example-host-repo-a", REPO_A, 7);
    let unread = Local {
        name: "example-host-repo-a".to_owned(),
        known: None,
    };
    let plan = plan(
        MACHINE,
        &urls(&[REPO_B]),
        &[unread],
        std::slice::from_ref(&opened),
    );
    assert_eq!(plan.closes, []);
    // It may be the registration of the picked repository.
    assert_eq!(plan.adds, []);
    assert_eq!(plan.kept, [opened]);
    assert_eq!(plan.unread, ["example-host-repo-a"]);
}

#[test]
fn a_name_that_another_registration_has_is_told_and_not_taken() {
    let theirs = local("Example-Host-Repo-A", REPO_B, 3);
    let plan = plan(MACHINE, &urls(&[REPO_A]), &[theirs], &[]);
    assert_eq!(plan.adds, []);
    assert_eq!(plan.taken, ["example-host-repo-a"]);
}

#[test]
fn a_name_holds_only_the_characters_of_a_registration_name() {
    assert_eq!(
        name_for("example-host", "repo.a_1"),
        "example-host-repo.a_1"
    );
    assert_eq!(name_for("my host/..", "a b"), "my-host-..-a-b");
    assert_eq!(name_for(".hidden", "repo"), "-hidden-repo");
    for (machine, repo) in [("../..", ".."), ("a\nb", "c\u{0}d"), ("é", "ş")] {
        let name = name_for(machine, repo);
        crate::registrations::check_name(&name).unwrap();
        assert!(!name.starts_with('.') && !name.contains('/'), "{name}");
    }
}

fn marks_in(dir: &TempDir, text: &str) -> Marks {
    let marks = Marks::new(dir.path());
    fs::write(&marks.path, text).unwrap();
    fs::set_permissions(&marks.path, fs::Permissions::from_mode(0o600)).unwrap();
    marks
}

#[test]
fn the_marks_come_back_as_they_were_written() {
    let dir = TempDir::new().unwrap();
    let marks = Marks::new(dir.path());
    assert_eq!(marks.read().unwrap(), []);
    let written = [mark("example-host-repo-a", REPO_A, 7)];
    marks.write(&written).unwrap();
    assert_eq!(marks.read().unwrap(), written);
    let mode = fs::metadata(&marks.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// A file with more marks than are read would stop every later look.
#[test]
fn the_oldest_closed_marks_go_when_the_file_is_full() {
    let dir = TempDir::new().unwrap();
    let marks = Marks::new(dir.path());
    let old = closed(mark("old", REPO_A, 1));
    let new = closed(mark("new", REPO_B, 2));
    let open = (0..999).map(|number| mark(&format!("open-{number}"), REPO_A, number));
    let mut written = vec![old];
    written.extend(open);
    written.push(new);
    marks.write(&written).unwrap();
    assert_eq!(marks.read().unwrap(), written[1..]);
}

#[test]
fn a_file_of_marks_that_is_not_one_is_refused() {
    let many = serde_json::to_string(&vec![mark("a", REPO_A, 1); 1001]).unwrap();
    let unknown = format!("[{{\"name\":\"a\",\"url\":\"{REPO_A}\",\"agent_id\":1,\"more\":1}}]");
    let negative = format!("[{{\"name\":\"a\",\"url\":\"{REPO_A}\",\"agent_id\":-1}}]");
    for text in [
        "",
        "{",
        "{}",
        "[1]",
        "[{\"name\":\"a\"}]",
        &unknown,
        &negative,
        &many,
    ] {
        let dir = TempDir::new().unwrap();
        let marks = marks_in(&dir, text);
        marks.read().unwrap_err();
        assert_eq!(fs::read_to_string(&marks.path).unwrap(), text);
    }
}

#[test]
fn a_file_of_marks_over_the_size_that_is_read_is_refused() {
    // Text that holds no mark, so only its size can refuse it.
    let text = format!("[{}]", " ".repeat(512 * 1024));
    let dir = TempDir::new().unwrap();
    let marks = marks_in(&dir, &text);
    marks.read().unwrap_err();
    assert_eq!(fs::read_to_string(&marks.path).unwrap(), text);
    // The same text within the size is the file of no mark.
    let marks = marks_in(&dir, "[  ]");
    assert_eq!(marks.read().unwrap(), []);
}

#[test]
fn a_file_of_marks_that_another_account_can_read_is_refused() {
    let dir = TempDir::new().unwrap();
    let marks = marks_in(&dir, "[]");
    fs::set_permissions(&marks.path, fs::Permissions::from_mode(0o644)).unwrap();
    marks.read().unwrap_err();
}

/// What GitHub answers to a read, in order; the last answer stays.
type Reads = RefCell<VecDeque<Result<Option<Vec<&'static str>>, String>>>;

/// GitHub and the operations of a machine with the registrations of `store`.
struct Fake {
    store: Registrations,
    reads: Reads,
    read_count: Cell<usize>,
    /// The number that GitHub gives the next registration.
    next_id: Cell<u64>,
    /// How many starts find another operation running.
    busy: Cell<u32>,
    /// Why a registration cannot be added.
    refusal: RefCell<Option<&'static str>>,
    added: RefCell<Vec<String>>,
    /// The additions that took over the registration that GitHub lists.
    replaced: RefCell<Vec<String>>,
    closed: RefCell<Vec<String>>,
}

impl Fake {
    /// Writes the files of the registration `name` of `url`.
    fn register(&self, name: &str, url: &str, id: u64) {
        let dir = self.store.dir(name);
        fs::create_dir_all(&dir).unwrap();
        let text = format!(
            "{{\"agentId\": {id}, \"agentName\": \"{name}\", \"poolId\": 1, \"gitHubUrl\": \
             \"{url}\", \"serverUrl\": \"https://pipelines.actions.githubusercontent.com/t/\"}}"
        );
        let path = dir.join(".runner");
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn is_busy(&self) -> bool {
        let left = self.busy.get();
        self.busy.set(left.saturating_sub(1));
        left > 0
    }

    fn ended(state: State, failure: Option<&str>) -> oneshot::Receiver<Outcome> {
        let (reply, ended) = oneshot::channel();
        let outcome = Outcome {
            state,
            code: failure.map(|_| "taken_on_github"),
            failure: failure.map(str::to_owned),
        };
        reply.send(outcome).unwrap();
        ended
    }
}

impl Work for &Fake {
    async fn read(&self) -> Result<Option<Selection>, String> {
        tokio::task::yield_now().await;
        self.read_count.set(self.read_count.get() + 1);
        let mut reads = self.reads.borrow_mut();
        let read = if reads.len() > 1 {
            reads.pop_front().unwrap()
        } else {
            reads.front().unwrap().clone()
        };
        Ok(read?.map(|repositories| Selection {
            token: Some(Secret::new("example-installation-token".to_owned())),
            repositories: urls(&repositories),
        }))
    }

    async fn token(&self, _: &Selection, url: &GitHubUrl) -> Result<Secret, String> {
        tokio::task::yield_now().await;
        Ok(Secret::new(format!("token-for-{}", url.as_str())))
    }

    fn add(
        &self,
        addition: &Addition,
        token: Secret,
    ) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        if self.is_busy() {
            return Err(OperationError::Busy);
        }
        let Addition { url, name, replace } = addition;
        assert_eq!(token.expose(), format!("token-for-{}", url.as_str()));
        self.added.borrow_mut().push(name.clone());
        if let Some(number) = replace {
            self.replaced.borrow_mut().push(format!("{name} {number}"));
        }
        if let Some(refusal) = *self.refusal.borrow() {
            return Ok(Fake::ended(State::Failed, Some(refusal)));
        }
        self.register(name, url.as_str(), self.next_id.get());
        self.next_id.set(self.next_id.get() + 1);
        Ok(Fake::ended(State::Done, None))
    }

    fn close(&self, name: &str) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        if self.is_busy() {
            return Err(OperationError::Busy);
        }
        self.closed.borrow_mut().push(name.to_owned());
        // Only the files of the registration go; a directory that holds
        // another file stays.
        let dir = self.store.dir(name);
        fs::remove_file(dir.join(".runner")).unwrap();
        if fs::read_dir(&dir).unwrap().next().is_none() {
            fs::remove_dir(&dir).unwrap();
        }
        Ok(Fake::ended(State::Done, None))
    }
}

/// A machine whose GitHub App may see what `reads` tell.
struct Machine {
    root: TempDir,
    fake: Fake,
    log: Rc<RefCell<Console>>,
    turn: watch::Sender<bool>,
    seen: Seen,
}

impl Machine {
    fn new(reads: &[Result<Option<Vec<&'static str>>, String>]) -> Self {
        let root = TempDir::new().unwrap();
        let fake = Fake {
            store: Registrations::new(root.path()),
            reads: RefCell::new(reads.iter().cloned().collect()),
            read_count: Cell::new(0),
            next_id: Cell::new(40),
            busy: Cell::new(0),
            refusal: RefCell::new(None),
            added: RefCell::default(),
            replaced: RefCell::default(),
            closed: RefCell::default(),
        };
        Self {
            root,
            fake,
            log: Rc::default(),
            turn: watch::Sender::new(true),
            seen: Seen::default(),
        }
    }

    fn marks(&self) -> Marks {
        Marks::new(self.root.path())
    }

    fn sync(&self) -> AppSync<&Fake> {
        AppSync {
            work: &self.fake,
            store: self.fake.store.clone(),
            marks: self.marks(),
            machine: MACHINE.to_owned(),
            is_on: self.turn.subscribe(),
            seen: Rc::clone(&self.seen),
            clock: || UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            told: BTreeSet::new(),
        }
    }

    /// One look of a new process.
    async fn look(&self) -> Option<LastRead> {
        self.look_of(&mut self.sync()).await
    }

    async fn look_of(&self, sync: &mut AppSync<&Fake>) -> Option<LastRead> {
        sync.look(FAST, &self.log).await.unwrap()
    }

    fn registrations(&self) -> Vec<String> {
        self.fake.store.names().unwrap()
    }

    fn warnings(&self) -> Vec<String> {
        self.log.borrow().errors.clone()
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_look_opens_the_registration_of_each_picked_repository_once() {
    let machine = Machine::new(&[Ok(Some(vec![REPO_A, REPO_B]))]);
    machine.fake.register("by-hand", REPO_B, 5);
    let read = machine.look().await.unwrap();
    assert_eq!((read.repositories, read.failure), (Some(2), None));
    assert_eq!(read.at, "2023-11-14T22:13:20.000Z");
    assert_eq!(*machine.fake.added.borrow(), ["example-host-repo-a"]);
    assert_eq!(
        machine.marks().read().unwrap(),
        [mark("example-host-repo-a", REPO_A, 40)]
    );
    let line = "The registration example-host-repo-a was added, because the GitHub App may see \
                its repository.\n";
    assert_eq!(machine.log.borrow().output(), line);

    machine.look().await.unwrap();
    assert_eq!(machine.fake.added.borrow().len(), 1);
    assert_eq!(machine.registrations(), ["by-hand", "example-host-repo-a"]);
    assert_eq!(machine.warnings(), [] as [String; 0]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_repository_that_is_picked_no_more_loses_only_the_registration_opened_for_it() {
    let machine = Machine::new(&[Ok(Some(vec![REPO_A])), Ok(Some(vec![]))]);
    machine.fake.register("by-hand", REPO_B, 5);
    machine.look().await.unwrap();
    assert_eq!(machine.registrations(), ["by-hand", "example-host-repo-a"]);

    let read = machine.look().await.unwrap();
    assert_eq!(read.repositories, Some(0));
    assert_eq!(*machine.fake.closed.borrow(), ["example-host-repo-a"]);
    assert_eq!(machine.registrations(), ["by-hand"]);
    // The mark tells later that the name on GitHub is the one of this
    // machine.
    assert_eq!(
        machine.marks().read().unwrap(),
        [closed(mark("example-host-repo-a", REPO_A, 40))]
    );
    assert_eq!(*machine.fake.replaced.borrow(), [] as [&str; 0]);
    assert!(
        machine.log.borrow().output().contains(
            "The registration example-host-repo-a was closed, because the GitHub App may see \
             its repository no more. GitHub still lists it as offline.\n"
        ),
        "{}",
        machine.log.borrow().output()
    );

    // Picked again, it comes back under the same name.
    machine
        .fake
        .reads
        .borrow_mut()
        .push_back(Ok(Some(vec![REPO_A])));
    machine.fake.reads.borrow_mut().pop_front();
    machine.look().await.unwrap();
    assert_eq!(machine.registrations(), ["by-hand", "example-host-repo-a"]);
    // With the number that the closed registration had.
    assert_eq!(*machine.fake.replaced.borrow(), ["example-host-repo-a 40"]);
    assert_eq!(
        machine.marks().read().unwrap(),
        [mark("example-host-repo-a", REPO_A, 41)]
    );
}

/// The files of a registration go when it is closed, and a directory that
/// holds something else stays. It is a registration that cannot be read
/// then, so the log must tell why no repository gets a registration.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_closed_registration_whose_directory_stays_is_told_and_stops_new_ones() {
    let machine = Machine::new(&[
        Ok(Some(vec![REPO_A])),
        Ok(Some(vec![])),
        Ok(Some(vec![])),
        Ok(Some(vec![REPO_A, REPO_B])),
    ]);
    machine.look().await.unwrap();
    let dir = machine.fake.store.dir("example-host-repo-a");
    fs::write(dir.join("notes.txt"), "kept").unwrap();

    let mut sync = machine.sync();
    for _ in 0..3 {
        machine.look_of(&mut sync).await.unwrap();
    }
    assert_eq!(*machine.fake.closed.borrow(), ["example-host-repo-a"]);
    assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "kept");
    // Nothing gives this machine the name on GitHub again.
    assert_eq!(machine.marks().read().unwrap(), []);
    assert_eq!(machine.fake.added.borrow().len(), 1);
    let lines = [
        "The registration example-host-repo-a was closed, but its directory holds other files \
         and stays.",
        "No registration is added for the GitHub App while the registration example-host-repo-a \
         cannot be read.",
    ];
    assert_eq!(machine.warnings(), lines);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_repository_that_only_one_read_misses_keeps_its_registration() {
    for second in [Ok(Some(vec![REPO_A])), Err("502".to_owned()), Ok(None)] {
        let machine = Machine::new(&[Ok(Some(vec![REPO_A])), Ok(Some(vec![])), second]);
        machine.look().await.unwrap();
        let before = machine.fake.read_count.get();
        machine.look().await;
        // The repository was asked for a second time before any close.
        assert_eq!(machine.fake.read_count.get(), before + 2);
        assert_eq!(*machine.fake.closed.borrow(), [] as [&str; 0]);
        assert_eq!(machine.registrations(), ["example-host-repo-a"]);
        assert_eq!(machine.marks().read().unwrap().len(), 1);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_read_that_fails_changes_nothing_and_is_written_once() {
    let failed = Err("GitHub answered 401".to_owned());
    let machine = Machine::new(&[Ok(Some(vec![REPO_A])), failed, Ok(Some(vec![REPO_A]))]);
    machine.look().await.unwrap();
    machine.fake.reads.borrow_mut().pop_back();

    let mut sync = machine.sync();
    for _ in 0..3 {
        let read = machine.look_of(&mut sync).await.unwrap();
        assert_eq!(read.repositories, None);
        assert_eq!(read.failure.as_deref(), Some("GitHub answered 401"));
    }
    assert_eq!(*machine.fake.closed.borrow(), [] as [&str; 0]);
    assert_eq!(machine.registrations(), ["example-host-repo-a"]);
    assert_eq!(machine.marks().read().unwrap().len(), 1);
    let line = "The repositories of the GitHub App were not read: GitHub answered 401";
    assert_eq!(machine.warnings(), [line]);

    // Another cause is news.
    let other = Err("GitHub answered 502".to_owned());
    machine.fake.reads.borrow_mut().push_back(other);
    machine.fake.reads.borrow_mut().pop_front();
    machine.look_of(&mut sync).await.unwrap();
    let second = "The repositories of the GitHub App were not read: GitHub answered 502";
    assert_eq!(machine.warnings(), [line, second]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn broken_marks_stop_the_look_before_any_change() {
    let machine = Machine::new(&[Ok(Some(vec![REPO_A]))]);
    machine.fake.register("example-host-repo-b", REPO_B, 5);
    let path = machine.root.path().join("github-app-registrations.json");
    fs::write(&path, "{").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let read = machine.look().await.unwrap();
    assert!(read.failure.is_some(), "{read:?}");
    assert_eq!(*machine.fake.added.borrow(), [] as [&str; 0]);
    assert_eq!(*machine.fake.closed.borrow(), [] as [&str; 0]);
    assert_eq!(fs::read_to_string(&path).unwrap(), "{");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_server_without_an_app_does_nothing_and_shows_no_read() {
    let machine = Machine::new(&[Ok(None)]);
    machine.fake.register("example-host-repo-a", REPO_A, 5);
    machine.seen.replace(Some(LastRead {
        at: "then".to_owned(),
        repositories: Some(1),
        failure: None,
    }));
    assert_eq!(machine.look().await, None);
    assert_eq!(*machine.seen.borrow(), None);
    assert_eq!(machine.registrations(), ["example-host-repo-a"]);
    assert_eq!(machine.warnings(), [] as [String; 0]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_registration_that_github_refuses_is_told_once_and_gets_no_mark() {
    let machine = Machine::new(&[Ok(Some(vec![REPO_A]))]);
    machine.fake.refusal.replace(Some("the token\nwas refused"));
    let mut sync = machine.sync();
    for _ in 0..2 {
        let read = machine.look_of(&mut sync).await.unwrap();
        // The repositories were read; one of them has no registration yet.
        assert_eq!((read.repositories, read.failure), (Some(1), None));
    }
    assert_eq!(machine.fake.added.borrow().len(), 2);
    assert_eq!(machine.marks().read().unwrap(), []);
    // A line break of the failure must not start a line of its own.
    let line = "The registration example-host-repo-a for the GitHub App was not added: the \
                token\\nwas refused";
    assert_eq!(machine.warnings(), [line]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_operation_of_the_admin_is_waited_for_and_not_cut() {
    let machine = Machine::new(&[Ok(Some(vec![REPO_A]))]);
    machine.fake.busy.set(2);
    machine.look().await.unwrap();
    assert_eq!(machine.registrations(), ["example-host-repo-a"]);

    // An operation that does not end in the time of a look: the next look
    // tries again.
    let machine = Machine::new(&[Ok(Some(vec![REPO_A]))]);
    machine.fake.busy.set(3);
    let read = machine.look().await.unwrap();
    assert_eq!(read.failure, None);
    assert_eq!(machine.registrations(), [] as [&str; 0]);
    assert_eq!(machine.warnings(), [] as [String; 0]);
    machine.look().await.unwrap();
    assert_eq!(machine.registrations(), ["example-host-repo-a"]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn nothing_is_read_while_the_setting_is_off_and_a_look_comes_when_it_is_turned_on() {
    let machine = Machine::new(&[Ok(Some(vec![REPO_A]))]);
    machine.turn.send_replace(false);
    let following = machine.sync().follow(FAST, &machine.log);
    let turning = async {
        tokio::time::sleep(Duration::from_hours(3)).await;
        assert_eq!(machine.fake.read_count.get(), 0);
        machine.turn.send_replace(true);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(machine.registrations(), ["example-host-repo-a"]);
        assert_eq!(
            machine.seen.borrow().as_ref().unwrap().repositories,
            Some(1)
        );
        let reads = machine.fake.read_count.get();
        machine.turn.send_replace(false);
        tokio::time::sleep(Duration::from_hours(3)).await;
        assert_eq!(machine.fake.read_count.get(), reads);
    };
    tokio::select! {
        ended = following => panic!("the following ended: {ended:?}"),
        () = turning => {}
    }
}

// What GitHub tells about the App. The requests and answers are those of
// the GitHub REST API documentation: "List installations for the
// authenticated app", "Create an installation access token for an app" and
// "List repositories accessible to the app installation".

const INSTALLATION_TOKEN: &str = "installation-value-for-tests";

fn no_wait() -> Duration {
    Duration::ZERO
}

/// A server with the App of the tests, whose GitHub is `tls`.
fn source(tls: &TlsMock, data: &Path) -> Source {
    Source {
        api: Api::with_base(tls.url("/"), no_wait),
        client: tls.trusting_client(),
        apps: AppStore::new(data),
        clock: SystemTime::now,
    }
}

/// GitHub answers the list of the installations with `answer`, `calls`
/// times.
async fn installations(tls: &TlsMock, answer: ResponseTemplate, calls: impl Into<Times>) {
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(answer)
        .expect(calls)
        .mount(tls.server())
        .await;
}

fn installed_in(accounts: &[(u64, &str)]) -> ResponseTemplate {
    let list: Vec<_> = accounts
        .iter()
        .map(|(id, login)| json!({ "id": id, "account": { "login": login } }))
        .collect();
    ResponseTemplate::new(200).set_body_json(list)
}

/// GitHub gives the token of `installation`, `calls` times.
async fn tokens(tls: &TlsMock, installation: u64, calls: u64) {
    let answer = ResponseTemplate::new(201).set_body_json(json!({
        "token": INSTALLATION_TOKEN,
        "expires_at": "2016-07-11T22:14:10Z",
    }));
    Mock::given(method("POST"))
        .and(path(format!(
            "/app/installations/{installation}/access_tokens"
        )))
        .respond_with(answer)
        .expect(calls)
        .mount(tls.server())
        .await;
}

/// GitHub lists the repositories `names` of `total` to the installation.
async fn repositories(tls: &TlsMock, total: usize, names: &[&str]) {
    let one = |name: &&str| {
        json!({
            "id": 1,
            "name": name,
            "full_name": format!("example-owner/{name}"),
            "owner": { "login": "example-owner" },
        })
    };
    let list: Vec<_> = names.iter().map(one).collect();
    let answer = ResponseTemplate::new(200).set_body_json(json!({
        "total_count": total,
        "repository_selection": "selected",
        "repositories": list,
    }));
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(header(
            "authorization",
            format!("Bearer {INSTALLATION_TOKEN}"),
        ))
        .respond_with(answer)
        .mount(tls.server())
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_repositories_are_those_of_the_installation_in_the_account_of_the_owner() {
    let tls = TlsMock::start().await;
    let data = TempDir::new().unwrap();
    connect_example(data.path());
    // GitHub writes the name of an account in the case that its owner chose.
    let accounts = [(12, "example-org"), (11, "Example-Owner")];
    installations(&tls, installed_in(&accounts), 1).await;
    tokens(&tls, 11, 1).await;
    // The installation in another account is never used.
    tokens(&tls, 12, 0).await;
    repositories(&tls, 1, &["repo-a"]).await;

    let source = source(&tls, data.path());
    let selection = source.read().await.unwrap().unwrap();
    assert_eq!(selection.repositories, urls(&[REPO_A]));
    assert_eq!(selection.token.unwrap().expose(), INSTALLATION_TOKEN);
}

#[tokio::test(flavor = "current_thread")]
async fn an_app_that_only_another_account_installed_may_see_no_repository() {
    let tls = TlsMock::start().await;
    let data = TempDir::new().unwrap();
    connect_example(data.path());
    installations(&tls, installed_in(&[(12, "example-org")]), 1).await;
    tokens(&tls, 12, 0).await;

    let source = source(&tls, data.path());
    let selection = source.read().await.unwrap().unwrap();
    assert_eq!(selection.repositories, []);
    assert!(selection.token.is_none());
    let token = source.token(&selection, &urls(&[REPO_A])[0]).await;
    assert!(token.is_err());
}

/// An answer that only looks like "no repository" would close every
/// registration that was opened for the App.
#[tokio::test(flavor = "current_thread")]
async fn an_answer_of_github_that_cannot_be_used_is_a_failure_and_no_empty_list() {
    let refused = ResponseTemplate::new(401).set_body_json(json!({ "message": "Bad credentials" }));
    let tls = TlsMock::start().await;
    let data = TempDir::new().unwrap();
    connect_example(data.path());
    installations(&tls, refused, 1..).await;
    tokens(&tls, 11, 0).await;
    assert!(source(&tls, data.path()).read().await.is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn a_list_of_repositories_that_cannot_be_used_is_a_failure_and_no_shorter_list() {
    // More repositories than are read, and names that are no names of a
    // repository.
    for (total, names) in [(1001, vec!["repo-a"]), (1, vec![".."]), (1, vec!["a/b"])] {
        let tls = TlsMock::start().await;
        let data = TempDir::new().unwrap();
        connect_example(data.path());
        installations(&tls, installed_in(&[(11, "example-owner")]), 1).await;
        tokens(&tls, 11, 1).await;
        repositories(&tls, total, &names).await;
        let read = source(&tls, data.path()).read().await;
        assert!(read.is_err(), "{total} {names:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_file_of_the_app_that_cannot_be_used_is_a_failure_before_any_request() {
    let tls = TlsMock::start().await;
    installations(&tls, installed_in(&[(11, "example-owner")]), 0).await;

    // A server without an App has nothing to read.
    let data = TempDir::new().unwrap();
    let read = source(&tls, data.path()).read().await;
    assert!(matches!(read, Ok(None)));

    let file = data.path().join("github-app.json");
    connect_example(data.path());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let before = fs::read(&file).unwrap();
    assert!(source(&tls, data.path()).read().await.is_err());
    assert_eq!(fs::read(&file).unwrap(), before);

    fs::remove_file(&file).unwrap();
    files::write_private(&file, b"{").unwrap();
    assert!(source(&tls, data.path()).read().await.is_err());
    assert_eq!(fs::read(&file).unwrap(), b"{");
}
