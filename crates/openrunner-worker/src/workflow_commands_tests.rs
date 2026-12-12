use super::*;

#[test]
fn parses_v2_and_v1_with_exact_unescaping() {
    let v2 = ActionCommand::parse(
        "  ::error file=a%3Ab%2Cc.rs,line=3,title=T%0A2::msg%0D%0Aline%25done",
        None,
    );
    assert_eq!(
        v2,
        Some(ActionCommand {
            command: "error".to_owned(),
            properties: vec![
                ("file".to_owned(), "a:b,c.rs".to_owned()),
                ("line".to_owned(), "3".to_owned()),
                ("title".to_owned(), "T\n2".to_owned()),
            ],
            data: "msg\r\nline%done".to_owned(),
        })
    );

    let v1 = ActionCommand::parse(
        "prefix ##[warning file=x%3By%5Dz;col=4]hello%3Bworld%5D%25",
        None,
    );
    assert_eq!(
        v1,
        Some(ActionCommand {
            command: "warning".to_owned(),
            properties: vec![
                ("file".to_owned(), "x;y]z".to_owned()),
                ("col".to_owned(), "4".to_owned()),
            ],
            data: "hello;world]%".to_owned(),
        })
    );

    assert_eq!(ActionCommand::parse("::unknown::x", None), None);
    assert_eq!(ActionCommand::parse("plain text", None), None);
}

#[test]
fn add_mask_echoes_asterisks_when_echo_is_on_and_warns_when_blank() {
    let mut off = CommandState::new(false);
    assert_eq!(
        off.process("::add-mask::secret-val", CommandConfig::default()),
        CommandOutcome::Handled(vec![CommandEffect::AddMask {
            data: "secret-val".to_owned()
        }])
    );

    let mut on = CommandState::new(true);
    assert_eq!(
        on.process("::add-mask::secret-val", CommandConfig::default()),
        CommandOutcome::Handled(vec![
            CommandEffect::Output("::add-mask::***".to_owned()),
            CommandEffect::AddMask {
                data: "secret-val".to_owned()
            }
        ])
    );

    let blank = on.process("::add-mask::   ", CommandConfig::default());
    assert!(matches!(
        blank,
        CommandOutcome::Handled(ref effects)
            if matches!(
                effects.as_slice(),
                [CommandEffect::Issue(ParsedIssue { level: IssueLevel::Warning, .. })]
            )
    ));
}

#[test]
fn stop_commands_pauses_resumes_masks_long_tokens_and_rejects_reserved_tokens() {
    let mut state = CommandState::new(false);
    let stopped = state.process("::stop-commands::my-long-token", CommandConfig::default());
    assert_eq!(state.stop_token(), Some("my-long-token"));
    assert_eq!(
        stopped,
        CommandOutcome::Handled(vec![
            CommandEffect::AddMask {
                data: "my-long-token".to_owned()
            },
            CommandEffect::Output("::stop-commands::my-long-token".to_owned()),
            CommandEffect::Debug(
                "Paused processing commands until the token you called ::stopCommands:: with is received"
                    .to_owned()
            ),
        ])
    );

    assert!(matches!(
        state.process("::error::should not run", CommandConfig::default()),
        CommandOutcome::NotHandled { debug: Some(_) }
    ));

    let resumed = state.process("::my-long-token::", CommandConfig::default());
    assert_eq!(state.stop_token(), None);
    assert_eq!(
        resumed,
        CommandOutcome::Handled(vec![
            CommandEffect::Output("::my-long-token::".to_owned()),
            CommandEffect::Debug("Resume processing commands".to_owned()),
        ])
    );

    for bad in ["", "pause-logging", "error", "stop-commands"] {
        let mut s = CommandState::new(false);
        let outcome = s.process(&format!("::stop-commands::{bad}"), CommandConfig::default());
        assert_eq!(s.stop_token(), None);
        assert!(matches!(
            outcome,
            CommandOutcome::Handled(ref items)
                if items.contains(&CommandEffect::FailCommand)
                    && items.contains(&CommandEffect::Telemetry(format!(
                        "Invoked ::stopCommand:: with token: [{bad}]"
                    )))
        ));
    }
}

#[test]
fn notice_gates_on_enhanced_annotations_and_ranges_are_validated() {
    let mut state = CommandState::new(false);
    let notice_off = state.process("::notice::hi", CommandConfig::default());
    assert!(matches!(
        notice_off,
        CommandOutcome::NotHandled { debug: Some(_) }
    ));

    let cfg = CommandConfig {
        enhanced_annotations: true,
        ..CommandConfig::default()
    };
    let notice_on = state.process(
        "::notice file=a.rs,line=2,endLine=2,col=5,endColumn=3,title=T::hi",
        cfg,
    );
    assert!(matches!(
        notice_on,
        CommandOutcome::Handled(ref items)
            if matches!(
                items.last(),
                Some(CommandEffect::Issue(ParsedIssue {
                    level: IssueLevel::Notice,
                    file: Some(_),
                    line: Some(2),
                    end_line: Some(2),
                    col: None,
                    end_col: None,
                    title: Some(_),
                    ..
                }))
            )
    ));

    let multi_line_col = state.process("::error line=1,endLine=4,col=2::bad", cfg);
    assert!(matches!(
        multi_line_col,
        CommandOutcome::Handled(ref items)
            if matches!(
                items.last(),
                Some(CommandEffect::Issue(ParsedIssue {
                    line: Some(1),
                    end_line: Some(4),
                    col: None,
                    end_col: None,
                    ..
                }))
            )
    ));
}

#[test]
fn set_env_add_path_and_deprecated_output_state_follow_config_gates() {
    let mut state = CommandState::new(false);
    let denied = state.process("::set-env name=FOO::bar", CommandConfig::default());
    assert!(matches!(
        denied,
        CommandOutcome::Handled(ref items) if items.contains(&CommandEffect::FailCommand)
    ));

    let allowed = CommandConfig {
        allow_unsecure_commands: true,
        deprecate_step_output: true,
        ..CommandConfig::default()
    };
    assert_eq!(
        state.process("::set-env name=FOO::bar", allowed),
        CommandOutcome::Handled(vec![
            CommandEffect::SetEnv {
                name: "FOO".to_owned(),
                value: "bar".to_owned(),
            },
            CommandEffect::Debug("FOO='bar'".to_owned()),
        ])
    );

    let blocked = state.process("::set-env name=NODE_OPTIONS::--inspect", allowed);
    assert!(matches!(
        blocked,
        CommandOutcome::Handled(ref items)
            if matches!(
                items.as_slice(),
                [CommandEffect::Issue(ParsedIssue { level: IssueLevel::Error, .. })]
            )
    ));

    let out1 = state.process("::set-output name=k::v1", allowed);
    let out2 = state.process("::set-output name=k::v2", allowed);
    assert!(matches!(
        out1,
        CommandOutcome::Handled(ref items)
            if items.contains(&CommandEffect::Telemetry("DeprecatedCommand: set-output".to_owned()))
                && items.contains(&CommandEffect::SetOutput {
                    name: "k".to_owned(),
                    value: "v1".to_owned()
                })
    ));
    assert!(matches!(
        out2,
        CommandOutcome::Handled(ref items)
            if !items.contains(&CommandEffect::Telemetry("DeprecatedCommand: set-output".to_owned()))
    ));
}

#[test]
fn echo_group_endgroup_and_debug_work_as_specified() {
    let mut state = CommandState::new(false);
    assert_eq!(
        state.process("::echo::on", CommandConfig::default()),
        CommandOutcome::Handled(vec![CommandEffect::Debug(
            "Setting echo command value to 'on'".to_owned()
        )])
    );
    assert!(state.echo());
    assert_eq!(
        state.process("::group::Build", CommandConfig::default()),
        CommandOutcome::Handled(vec![
            CommandEffect::Output("::group::Build".to_owned()),
            CommandEffect::Output("##[group]Build".to_owned()),
        ])
    );
    assert_eq!(
        state.process("::echo::invalid", CommandConfig::default()),
        CommandOutcome::Handled(vec![
            CommandEffect::Output("::echo::invalid".to_owned()),
            error_issue("Unable to process command '::echo::invalid' successfully.".to_owned()),
            error_issue("Invalid echo command value. Possible values can be: 'on', 'off'. Current value is: 'invalid'.".to_owned()),
            CommandEffect::FailCommand,
        ])
    );
}
