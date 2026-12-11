//! Reads a template as a stream of scalars, sequence and mapping bounds,
//! expanding expressions on the way. Every step of work, every byte and
//! every level of nesting is charged here.

use openrunner_protocol::job_message::{Position, Token};

use crate::context::Context;
use crate::error::{DIRECTIVE_NOT_ALLOWED, Failure};
use crate::memory::MIN_OBJECT_SIZE;
use crate::node::{Kind, Node};

/// Evaluates the expressions the reader meets. Each result is a built node
/// whose bytes the method charges to the context memory; an `Err` is
/// recorded at the expression and the reader goes on.
pub(crate) trait Expand<'a> {
    /// An expression whose result may be any value.
    fn template(
        &mut self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
    ) -> Result<Node<'a>, Failure>;

    /// An expression whose result must be a string.
    fn string(
        &mut self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
    ) -> Result<Node<'a>, Failure>;

    /// An expression whose result must be a mapping.
    fn mapping(
        &mut self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
    ) -> Result<Node<'a>, Failure>;
}

/// Where the reader stands in one node.
#[derive(Clone, Copy)]
enum Step {
    Literal,
    Sequence {
        start: bool,
        index: usize,
    },
    Mapping {
        start: bool,
        index: usize,
        key: bool,
    },
    Expression {
        start: bool,
    },
    Insert {
        start: bool,
    },
}

struct State<'a> {
    node: Node<'a>,
    /// Bytes given back when the state is removed, besides the node's own.
    remove: i64,
    step: Step,
}

impl State<'_> {
    fn len(&self) -> usize {
        match self.node.kind() {
            Kind::Sequence(len) | Kind::Mapping(len) => len,
            _ => 0,
        }
    }

    fn is_end(&self) -> bool {
        match self.step {
            Step::Sequence { start, index } | Step::Mapping { start, index, .. } => {
                !start && index >= self.len()
            }
            Step::Expression { start } | Step::Insert { start } => !start,
            Step::Literal => false,
        }
    }
}

pub(crate) struct Reader<'a, 'f, H> {
    pub ctx: Context<'f>,
    hook: H,
    stack: Vec<State<'a>>,
    expanded: bool,
}

impl<'a, 'f, H: Expand<'a>> Reader<'a, 'f, H> {
    pub(crate) fn new(ctx: Context<'f>, hook: H) -> Self {
        Self {
            ctx,
            hook,
            stack: Vec::new(),
            expanded: false,
        }
    }

    /// Places the reader on `root`, which must be a literal, a sequence, a
    /// mapping or an expression.
    pub(crate) fn start(&mut self, root: &'a Token) -> Result<(), Failure> {
        let node = Node::Given(root);
        if matches!(node.kind(), Kind::Insert) {
            return Err(Failure::RootInsert);
        }
        self.ctx.memory.increment_events()?;
        self.create(node, 0)
    }

    pub(crate) fn into_context(self) -> Context<'f> {
        self.ctx
    }

    /// The next scalar, when the reader stands on one.
    pub(crate) fn allow_scalar(&mut self, expand: bool) -> Result<Option<Token>, Failure> {
        self.begin(expand)?;
        let Some(state) = self.stack.last() else {
            return Ok(None);
        };
        if !state.node.is_scalar() {
            return Ok(None);
        }
        let token = state.node.to_token();
        let bytes = state.node.bytes();
        self.ctx.memory.add_bytes(bytes)?;
        self.move_next(false)?;
        Ok(Some(token))
    }

    /// The position of the next sequence, when the reader stands on its start.
    pub(crate) fn allow_sequence_start(
        &mut self,
        expand: bool,
    ) -> Result<Option<Position>, Failure> {
        self.begin(expand)?;
        match self.stack.last() {
            Some(
                state @ State {
                    step: Step::Sequence { start: true, .. },
                    ..
                },
            ) => {
                let position = state.node.position();
                self.ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
                self.move_next(false)?;
                Ok(Some(position))
            }
            _ => Ok(None),
        }
    }

    /// Whether the reader stood on a sequence end, which it then passes.
    pub(crate) fn allow_sequence_end(&mut self, expand: bool) -> Result<bool, Failure> {
        self.begin(expand)?;
        let at_end = matches!(
            self.stack.last(),
            Some(state @ State { step: Step::Sequence { .. }, .. }) if state.is_end()
        );
        if at_end {
            self.move_next(false)?;
        }
        Ok(at_end)
    }

    /// The position of the next mapping, when the reader stands on its start.
    pub(crate) fn allow_mapping_start(
        &mut self,
        expand: bool,
    ) -> Result<Option<Position>, Failure> {
        self.begin(expand)?;
        match self.stack.last() {
            Some(
                state @ State {
                    step: Step::Mapping { start: true, .. },
                    ..
                },
            ) => {
                let position = state.node.position();
                self.ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
                self.move_next(false)?;
                Ok(Some(position))
            }
            _ => Ok(None),
        }
    }

    /// Whether the reader stood on a mapping end, which it then passes.
    pub(crate) fn allow_mapping_end(&mut self, expand: bool) -> Result<bool, Failure> {
        self.begin(expand)?;
        let at_end = matches!(
            self.stack.last(),
            Some(state @ State { step: Step::Mapping { .. }, .. }) if state.is_end()
        );
        if at_end {
            self.move_next(false)?;
        }
        Ok(at_end)
    }

    /// Fails unless the whole template was read.
    pub(crate) fn read_end(&mut self) -> Result<(), Failure> {
        self.ctx.memory.increment_events()?;
        if self.stack.is_empty() {
            Ok(())
        } else {
            Err(Failure::State("expected end of template object"))
        }
    }

    pub(crate) fn read_mapping_end(&mut self) -> Result<(), Failure> {
        if self.allow_mapping_end(false)? {
            Ok(())
        } else {
            Err(Failure::State("expected the mapping end"))
        }
    }

    /// Passes the current sequence item without reading inside it.
    pub(crate) fn skip_sequence_item(&mut self) -> Result<(), Failure> {
        self.ctx.memory.increment_events()?;
        if !matches!(self.parent_step(), Some(Step::Sequence { .. })) {
            return Err(Failure::State("expected a sequence item to skip"));
        }
        self.move_next(true)
    }

    /// Passes the current mapping key without reading inside it.
    pub(crate) fn skip_mapping_key(&mut self) -> Result<(), Failure> {
        self.ctx.memory.increment_events()?;
        if !matches!(self.parent_step(), Some(Step::Mapping { key: true, .. })) {
            return Err(Failure::State("expected a mapping key to skip"));
        }
        self.move_next(true)
    }

    /// Passes the current mapping value without reading inside it.
    pub(crate) fn skip_mapping_value(&mut self) -> Result<(), Failure> {
        self.ctx.memory.increment_events()?;
        if !matches!(self.parent_step(), Some(Step::Mapping { key: false, .. })) {
            return Err(Failure::State("expected a mapping value to skip"));
        }
        self.move_next(true)
    }

    fn begin(&mut self, expand: bool) -> Result<(), Failure> {
        self.ctx.memory.increment_events()?;
        if expand {
            self.unravel(true)?;
        }
        Ok(())
    }

    fn parent_step(&self) -> Option<Step> {
        let len = self.stack.len();
        len.checked_sub(2).map(|index| self.stack[index].step)
    }

    fn grandparent_step(&self) -> Option<Step> {
        let len = self.stack.len();
        len.checked_sub(3).map(|index| self.stack[index].step)
    }

    /// Pushes a state for `node`, charging its bytes and one level.
    fn create(&mut self, node: Node<'a>, remove: i64) -> Result<(), Failure> {
        let step = match node.kind() {
            Kind::Sequence(_) => Step::Sequence {
                start: true,
                index: 0,
            },
            Kind::Mapping(_) => Step::Mapping {
                start: true,
                index: 0,
                key: false,
            },
            Kind::Expression(_) => Step::Expression { start: true },
            Kind::Insert if remove > 0 => return Err(Failure::State("bytes on a directive")),
            Kind::Insert => Step::Insert { start: true },
            _ => Step::Literal,
        };
        self.ctx.memory.add_bytes(node.bytes())?;
        self.ctx.memory.increment_depth()?;
        self.stack.push(State { node, remove, step });
        Ok(())
    }

    /// Pops the current state and gives back its bytes and level.
    fn remove(&mut self) -> Result<(), Failure> {
        let state = self
            .stack
            .pop()
            .ok_or(Failure::State("no state to remove"))?;
        self.ctx.memory.subtract_bytes(state.node.bytes())?;
        self.ctx.memory.decrement_depth();
        if state.remove > 0 {
            self.ctx.memory.subtract_bytes(state.remove)?;
        }
        Ok(())
    }

    /// Moves the current sequence or mapping to its next part and pushes a
    /// state for that part; at the end nothing is pushed.
    fn advance(&mut self) -> Result<(), Failure> {
        let state = self
            .stack
            .last_mut()
            .ok_or(Failure::State("no state to advance"))?;
        let len = state.len();
        let (index, value) = match &mut state.step {
            Step::Sequence { start, index } => {
                if *start {
                    *start = false;
                } else {
                    *index += 1;
                }
                (*index, None)
            }
            Step::Mapping { start, index, key } => {
                if *start {
                    *start = false;
                    *key = true;
                } else if *key {
                    *key = false;
                } else {
                    *index += 1;
                    *key = true;
                }
                (*index, Some(!*key))
            }
            _ => return Err(Failure::State("advance on a scalar")),
        };
        if index >= len {
            return Ok(());
        }
        let part = match value {
            None => state.node.item(index),
            Some(value) => state.node.pair_part(index, value),
        };
        let part = part.ok_or(Failure::State("missing part"))?;
        self.create(part, 0)
    }

    /// Marks the current expression or directive as entered.
    fn mark_started(&mut self) {
        if let Some(state) = self.stack.last_mut() {
            match &mut state.step {
                Step::Expression { start } | Step::Insert { start } => *start = false,
                _ => {}
            }
        }
    }

    fn move_next(&mut self, skip: bool) -> Result<(), Failure> {
        self.ctx.memory.increment_events()?;
        let Some(state) = self.stack.last() else {
            return Ok(());
        };
        let enter = !skip
            && matches!(
                state.step,
                Step::Sequence { start: true, .. } | Step::Mapping { start: true, .. }
            );
        if enter {
            self.advance()?;
        } else {
            let in_collection = matches!(
                self.parent_step(),
                Some(Step::Sequence { .. } | Step::Mapping { .. })
            );
            self.remove()?;
            if in_collection {
                self.advance()?;
            }
        }
        self.expanded = false;
        self.unravel(false)
    }

    fn unravel(&mut self, expand: bool) -> Result<(), Failure> {
        if self.expanded {
            return Ok(());
        }
        while self.unravel_once(expand)? {
            self.ctx.memory.increment_events()?;
        }
        self.expanded = expand;
        Ok(())
    }

    /// One unravel step; false when the reader stands still.
    fn unravel_once(&mut self, expand: bool) -> Result<bool, Failure> {
        let Some(state) = self.stack.last() else {
            return Ok(false);
        };
        let at_end = state.is_end();
        match state.step {
            Step::Literal => Ok(false),
            Step::Expression { start: true } => self.expression_start(expand),
            Step::Expression { start: false } => self.end_expression().map(|()| true),
            Step::Mapping { start, .. } => self.unravel_mapping(start, at_end),
            Step::Sequence { start, .. } => self.unravel_sequence(start, at_end),
            Step::Insert { start } => self.unravel_insert(start, expand),
        }
    }

    fn unravel_mapping(&mut self, start: bool, at_end: bool) -> Result<bool, Failure> {
        if at_end && matches!(self.parent_step(), Some(Step::Insert { .. })) {
            self.remove()?;
            return Ok(true);
        }
        if start || at_end {
            return Ok(false);
        }
        Err(Failure::State("mapping inside its pairs"))
    }

    fn unravel_sequence(&mut self, start: bool, at_end: bool) -> Result<bool, Failure> {
        let closes_insertion = matches!(self.parent_step(), Some(Step::Expression { .. }))
            && matches!(self.grandparent_step(), Some(Step::Sequence { .. }));
        if at_end && closes_insertion {
            self.remove()?;
            return Ok(true);
        }
        if start || at_end {
            return Ok(false);
        }
        Err(Failure::State("sequence inside its items"))
    }

    fn unravel_insert(&mut self, start: bool, expand: bool) -> Result<bool, Failure> {
        if !start {
            self.end_expression()?;
            return Ok(true);
        }
        if matches!(self.parent_step(), Some(Step::Mapping { key: true, .. })) {
            if !expand {
                return Ok(false);
            }
            self.start_mapping_insertion()?;
            return Ok(true);
        }
        let position = self.current_position()?;
        self.ctx.error(&position, DIRECTIVE_NOT_ALLOWED)?;
        self.remove()?;
        self.create(Node::text("${{ insert }}".to_owned(), position), 0)?;
        Ok(true)
    }

    fn expression_start(&mut self, expand: bool) -> Result<bool, Failure> {
        let parent = self.parent_step();
        let known = matches!(
            parent,
            None | Some(Step::Sequence { .. } | Step::Mapping { .. })
        );
        if !known {
            return Err(Failure::State("expression under an expression"));
        }
        if !expand {
            return Ok(false);
        }
        match parent {
            Some(Step::Sequence { .. }) => self.sequence_item_expression()?,
            Some(Step::Mapping { key: true, .. }) => self.mapping_key_expression()?,
            _ => self.value_expression()?,
        }
        Ok(true)
    }

    fn current_position(&self) -> Result<Position, Failure> {
        let state = self
            .stack
            .last()
            .ok_or(Failure::State("no current state"))?;
        Ok(state.node.position())
    }

    fn current_expression(&self) -> Result<(String, Position), Failure> {
        let state = self
            .stack
            .last()
            .ok_or(Failure::State("no current state"))?;
        match state.node.kind() {
            Kind::Expression(text) => Ok((text.to_owned(), state.node.position())),
            _ => Err(Failure::State("expected an expression")),
        }
    }

    /// A sequence item expression: a sequence result is read in its place,
    /// another value as the item, and a failed one drops the item. The bytes
    /// of a failed evaluation stay charged.
    fn sequence_item_expression(&mut self) -> Result<(), Failure> {
        let (expression, position) = self.current_expression()?;
        let before = self.ctx.memory.bytes();
        let result = self.hook.template(&mut self.ctx, &expression, position);
        let remove = self.ctx.memory.bytes() - before;
        let value = self.recorded(result, position)?;
        self.mark_started();
        let Some(value) = value else {
            return Ok(());
        };
        let nested = matches!(value.kind(), Kind::Sequence(_));
        self.create(value, remove)?;
        if nested {
            self.advance()?;
        }
        Ok(())
    }

    /// A mapping key expression: a failed one drops the key and its value.
    /// The bytes of a failed evaluation stay charged.
    fn mapping_key_expression(&mut self) -> Result<(), Failure> {
        let (expression, position) = self.current_expression()?;
        let before = self.ctx.memory.bytes();
        let result = self.hook.string(&mut self.ctx, &expression, position);
        let remove = self.ctx.memory.bytes() - before;
        if let Some(value) = self.recorded(result, position)? {
            self.mark_started();
            return self.create(value, remove);
        }
        self.remove()?;
        self.advance()?;
        self.remove()?;
        self.advance()
    }

    /// A mapping value or root expression: a failed one gives an empty text.
    fn value_expression(&mut self) -> Result<(), Failure> {
        let (expression, position) = self.current_expression()?;
        let before = self.ctx.memory.bytes();
        let result = self.hook.template(&mut self.ctx, &expression, position);
        let remove = self.ctx.memory.bytes() - before;
        let value = self
            .recorded(result, position)?
            .unwrap_or_else(|| Node::text(String::new(), position));
        self.mark_started();
        self.create(value, remove)
    }

    /// An `insert` key: the pairs of its mapping value are read in its place.
    fn start_mapping_insertion(&mut self) -> Result<(), Failure> {
        let Some(Step::Mapping { index, .. }) = self.parent_step() else {
            return Err(Failure::State("directive outside a mapping"));
        };
        let parent = &self.stack[self.stack.len() - 2];
        let nested = parent
            .node
            .pair_part(index, true)
            .ok_or(Failure::State("missing directive value"))?;
        let (mapping, remove) = self.insertion_mapping(nested)?;
        self.mark_started();
        match mapping {
            Some(mapping) if matches!(mapping.kind(), Kind::Mapping(len) if len > 0) => {
                self.create(mapping, remove)?;
                self.advance()
            }
            _ => {
                if remove > 0 {
                    self.ctx.memory.subtract_bytes(remove)?;
                }
                Ok(())
            }
        }
    }

    /// The mapping an `insert` key reads, with the bytes its evaluation used.
    fn insertion_mapping(&mut self, nested: Node<'a>) -> Result<(Option<Node<'a>>, i64), Failure> {
        let position = nested.position();
        match nested.kind() {
            Kind::Mapping(_) => Ok((Some(nested), 0)),
            Kind::Expression(text) => {
                let expression = text.to_owned();
                let before = self.ctx.memory.bytes();
                let result = self.hook.mapping(&mut self.ctx, &expression, position);
                let remove = self.ctx.memory.bytes() - before;
                Ok((self.recorded(result, position)?, remove))
            }
            _ => {
                self.ctx.error(&position, "Expected a mapping")?;
                Ok((None, 0))
            }
        }
    }

    /// The node of an evaluation, or none after its error is recorded.
    fn recorded(
        &mut self,
        result: Result<Node<'a>, Failure>,
        position: Position,
    ) -> Result<Option<Node<'a>>, Failure> {
        match result {
            Ok(node) => Ok(Some(node)),
            Err(failure) => {
                self.ctx.error(&position, &failure.to_string())?;
                Ok(None)
            }
        }
    }

    /// Leaves an entered expression or directive.
    fn end_expression(&mut self) -> Result<(), Failure> {
        if self.stack.len() == 1 {
            return self.remove();
        }
        let directive = matches!(
            self.stack.last(),
            Some(State {
                step: Step::Insert { .. },
                ..
            })
        );
        self.remove()?;
        self.advance()?;
        if directive {
            self.remove()?;
            self.advance()?;
        }
        Ok(())
    }
}
