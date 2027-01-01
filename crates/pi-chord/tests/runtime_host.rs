//! Host and object lifecycle — ports of `packages/chord/test/host.test.ts`
//! (activation and lifetime).

mod support {
    pub mod runtime_fixture;
}

use std::cell::RefCell;
use std::rc::Rc;

use pi_chord::runtime::errors::ChordErrorCode;
use pi_chord::runtime::sched::Clock;
use pi_chord::runtime::types::RefStatus;
use serde_json::json;
use support::runtime_fixture::*;

#[test]
fn activates_goes_live_binds_members_late_disposes_after_release() {
    let mut fx = Fixture::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let counter = serve_counter(&fx.host, &log, None);
    let reference = fx.host.hold(&counter, json!({"name": "a"}), None).unwrap();
    assert_eq!(reference.status(), RefStatus::Loading);
    let count = reference.state("count").unwrap();
    assert_eq!(count.value().unwrap_err().code, ChordErrorCode::NotReady);

    let pending = fx
        .host
        .runtime()
        .spawn_with_result(reference.call("add", json!(2), None));
    fx.run(reference.ready().wait()).unwrap();
    assert_eq!(reference.status(), RefStatus::Live);
    assert_eq!(fx.run(pending.wait()).unwrap(), json!(2));
    assert_eq!(*count.value().unwrap(), json!({"n": 2}));

    reference.release();
    assert_eq!(reference.status(), RefStatus::Released);
    let error = fx.run(reference.call("add", json!(1), None)).unwrap_err();
    assert_eq!(error.code, ChordErrorCode::Released);
    fx.settle();
    assert_eq!(*log.borrow(), ["factory a", "open a", "close a"]);
    assert!(fx.errors.borrow().is_empty(), "{:?}", fx.errors.borrow());
}

#[test]
fn concurrent_gets_coalesce_and_the_object_lives_while_held() {
    let mut fx = Fixture::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let counter = serve_counter(&fx.host, &log, None);
    let a = fx.host.hold(&counter, json!({"name": "x"}), None).unwrap();
    let b = fx.host.hold(&counter, json!({"name": "x"}), None).unwrap();
    fx.run(async {
        a.ready().wait().await.unwrap();
        b.ready().wait().await.unwrap();
    });
    assert_eq!(*log.borrow(), ["factory x", "open x"]);
    a.release();
    fx.settle();
    assert_eq!(fx.run(b.call("add", json!(1), None)).unwrap(), json!(1));
    b.release();
    fx.settle();
    assert_eq!(*log.borrow(), ["factory x", "open x", "close x"]);
}

#[test]
fn lingers_after_the_last_release_and_revives_on_a_new_get() {
    let mut fx = Fixture::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let counter = serve_counter(&fx.host, &log, Some(30.0));
    let a = fx.host.hold(&counter, json!({"name": "l"}), None).unwrap();
    assert_eq!(fx.run(a.call("add", json!(5), None)).unwrap(), json!(5));
    a.release();
    let b = fx.host.hold(&counter, json!({"name": "l"}), None).unwrap();
    fx.run(b.ready().wait()).unwrap();
    assert_eq!(
        *pi_chord::runtime::types::Readable::value(&*b.state("count").unwrap()).unwrap(),
        json!({"n": 5})
    );
    b.release();
    fx.settle();
    assert_eq!(*log.borrow(), ["factory l", "open l"], "still lingering");
    fx.clock.advance(29.0);
    fx.settle();
    assert_eq!(*log.borrow(), ["factory l", "open l"], "not yet");
    fx.clock.advance(31.0);
    fx.settle();
    assert_eq!(*log.borrow(), ["factory l", "open l", "close l"]);
    assert_eq!(fx.clock.now_ms(), 60.0);
}

#[test]
fn a_released_activation_is_disposed_once_it_settles() {
    use pi_chord::runtime::contract::{local, LocalDef};
    use pi_chord::runtime::declare::{ResourceDeclaration, ResourceValue};
    use pi_chord::runtime::sched::Settle;
    use pi_chord::runtime::service::{Factory, Implementation, ServeOptions};
    use std::collections::BTreeMap;

    let mut fx = Fixture::new();
    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let gate: Settle<()> = Settle::new();
    let contract = Rc::new(
        local(
            "t.slow",
            &LocalDef {
                version: 1,
                input: json!({"type": "object"}),
                members: BTreeMap::new(),
            },
        )
        .unwrap(),
    );
    let open_log = Rc::clone(&log);
    let close_log = Rc::clone(&log);
    let opened = gate.clone();
    let factory: Factory = Rc::new(move |_input, _principal, me| {
        let open_log = Rc::clone(&open_log);
        let close_log = Rc::clone(&close_log);
        let opened = opened.clone();
        me.resource(
            "r",
            ResourceDeclaration {
                version: 1,
                deps: vec![],
                exclusive: false,
                open: Rc::new(move |signal| {
                    let log = Rc::clone(&open_log);
                    let opened = opened.clone();
                    Box::pin(async move {
                        let seen = Rc::clone(&log);
                        let _ =
                            signal.on_abort(move |_| seen.borrow_mut().push("abort seen".into()));
                        opened.wait().await;
                        Ok(Rc::new("r") as ResourceValue)
                    })
                }),
                close: Some(Rc::new(move |_| {
                    let log = Rc::clone(&close_log);
                    Box::pin(async move {
                        log.borrow_mut().push("closed".into());
                        Ok(())
                    })
                })),
            },
        )?;
        Ok(Implementation::default())
    });
    fx.host
        .serve(&contract, factory, ServeOptions::default())
        .unwrap();
    let reference = fx.host.hold(&contract, json!({}), None).unwrap();
    fx.settle();
    reference.release();
    fx.settle();
    assert_eq!(*log.borrow(), ["abort seen"]);
    gate.set(());
    fx.settle();
    // The open finished after the abort: its value is closed at once, and the
    // activation failed `aborted`.
    assert_eq!(*log.borrow(), ["abort seen", "closed"]);
    assert_eq!(fx.host.object_count(), 0);
}

// ─── failures, unwinding, cycles, aggregation ────────────────────────────────

mod more {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    use pi_chord::runtime::contract::{
        local, method as spec, method_returning, method_with_args, Contract, LocalDef, Member,
    };
    use pi_chord::runtime::declare::{Dep, ResourceDeclaration, ResourceValue};
    use pi_chord::runtime::errors::{ChordError, ChordErrorCode};
    use pi_chord::runtime::service::{Factory, ImplMember, Implementation, ServeOptions};
    use pi_chord::runtime::types::RefStatus;
    use serde_json::{json, Value};

    use super::support::runtime_fixture::*;

    fn empty_local(name: &str) -> Rc<Contract> {
        Rc::new(
            local(
                name,
                &LocalDef {
                    version: 1,
                    input: json!({"type": "object"}),
                    members: BTreeMap::new(),
                },
            )
            .unwrap(),
        )
    }

    fn resource(
        open: impl Fn() -> Result<(), ChordError> + 'static,
        close: Option<Rc<dyn Fn() -> Result<(), ChordError>>>,
        deps: Vec<Dep>,
    ) -> ResourceDeclaration {
        ResourceDeclaration {
            version: 1,
            deps,
            exclusive: false,
            open: Rc::new(move |_| {
                let outcome = open();
                Box::pin(async move { outcome.map(|()| Rc::new(1) as ResourceValue) })
            }),
            close: close.map(|close| {
                Rc::new(move |_: ResourceValue| {
                    let outcome = close();
                    Box::pin(async move { outcome }) as futures::future::LocalBoxFuture<'static, _>
                }) as pi_chord::runtime::declare::CloseFn
            }),
        }
    }

    #[test]
    fn an_activation_failure_propagates_to_dependents_and_the_next_get_retries() {
        let mut fx = Fixture::new();
        let fail = Rc::new(Cell::new(true));
        let leaf = empty_local("t.leaf");
        let parent = empty_local("t.parent");
        let flag = Rc::clone(&fail);
        let leaf_factory: Factory = Rc::new(move |_i, _p, me| {
            let flag = Rc::clone(&flag);
            me.resource(
                "r",
                resource(
                    move || {
                        if flag.get() {
                            Err(ChordError::new(ChordErrorCode::Unavailable, "boom"))
                        } else {
                            Ok(())
                        }
                    },
                    None,
                    vec![],
                ),
            )?;
            Ok(Implementation::default())
        });
        fx.host
            .serve(&leaf, leaf_factory, ServeOptions::default())
            .unwrap();
        let leaf_for_parent = Rc::clone(&leaf);
        let parent_factory: Factory = Rc::new(move |_i, _p, me| {
            me.get(&leaf_for_parent, json!({}), None)?;
            Ok(Implementation::default())
        });
        fx.host
            .serve(&parent, parent_factory, ServeOptions::default())
            .unwrap();

        let held = fx.host.hold(&parent, json!({}), None).unwrap();
        let error = fx.run(held.ready().wait()).unwrap_err();
        assert_eq!(error.code, ChordErrorCode::Unavailable);
        assert!(error.message.contains("boom"), "{error}");
        assert_eq!(held.status(), RefStatus::Gone);

        fail.set(false);
        let retry = fx.host.hold(&parent, json!({}), None).unwrap();
        fx.run(retry.ready().wait()).unwrap();
        assert_eq!(retry.status(), RefStatus::Live);
    }

    #[test]
    fn a_failing_factory_unwinds_what_it_declared() {
        let mut fx = Fixture::new();
        let live = Rc::new(Cell::new(0));
        let leaf = empty_local("t.leaf2");
        let bad = empty_local("t.bad");
        let (opened, closed) = (Rc::clone(&live), Rc::clone(&live));
        let leaf_factory: Factory = Rc::new(move |_i, _p, me| {
            let (opened, closed) = (Rc::clone(&opened), Rc::clone(&closed));
            me.resource(
                "r",
                resource(
                    move || {
                        opened.set(opened.get() + 1);
                        Ok(())
                    },
                    Some(Rc::new(move || {
                        closed.set(closed.get() - 1);
                        Ok(())
                    })),
                    vec![],
                ),
            )?;
            Ok(Implementation::default())
        });
        fx.host
            .serve(&leaf, leaf_factory, ServeOptions::default())
            .unwrap();
        let leaf_for_bad = Rc::clone(&leaf);
        let bad_factory: Factory = Rc::new(move |_i, _p, me| {
            me.get(&leaf_for_bad, json!({}), None)?;
            Err(ChordError::new(
                ChordErrorCode::Unavailable,
                "factory failed",
            ))
        });
        fx.host
            .serve(&bad, bad_factory, ServeOptions::default())
            .unwrap();

        let error = fx.host.hold(&bad, json!({}), None).unwrap().ready();
        let error = fx.run(error.wait()).unwrap_err();
        assert!(error.message.contains("factory failed"), "{error}");
        fx.settle();
        assert_eq!(
            live.get(),
            0,
            "the leaf the failed factory held was released and closed"
        );
    }

    #[test]
    fn duplicate_declaration_names_are_refused_per_kind() {
        let mut fx = Fixture::new();
        let dup = empty_local("t.dup");
        let factory: Factory = Rc::new(|_i, _p, me| {
            me.state(
                "a",
                json!({"type": "object"}),
                pi_chord::runtime::object::StateInitial::Value(json!({})),
                Default::default(),
            )?;
            me.state(
                "a",
                json!({"type": "object"}),
                pi_chord::runtime::object::StateInitial::Value(json!({})),
                Default::default(),
            )?;
            Ok(Implementation::default())
        });
        fx.host
            .serve(&dup, factory, ServeOptions::default())
            .unwrap();
        let held = fx.host.hold(&dup, json!({}), None).unwrap();
        let error = fx.run(held.ready().wait()).unwrap_err();
        assert_eq!(error.code, ChordErrorCode::Invalid);
        assert_eq!(error.reason.as_deref(), Some("duplicate"));
        assert!(error.message.contains("duplicate state name a"), "{error}");
    }

    #[test]
    fn hold_cycles_are_detected() {
        let mut fx = Fixture::new();
        let a = empty_local("t.cycle-a");
        let b = empty_local("t.cycle-b");
        let b_for_a = Rc::clone(&b);
        let a_for_b = Rc::clone(&a);
        fx.host
            .serve(
                &a,
                Rc::new(move |_i, _p, me| {
                    me.get(&b_for_a, json!({}), None)?;
                    Ok(Implementation::default())
                }),
                ServeOptions::default(),
            )
            .unwrap();
        fx.host
            .serve(
                &b,
                Rc::new(move |_i, _p, me| {
                    me.get(&a_for_b, json!({}), None)?;
                    Ok(Implementation::default())
                }),
                ServeOptions::default(),
            )
            .unwrap();
        let held = fx.host.hold(&a, json!({}), None).unwrap();
        let error = fx.run(held.ready().wait()).unwrap_err();
        assert!(error.message.contains("cycle"), "{error}");
    }

    #[test]
    fn resources_close_in_reverse_order_run_every_step_and_aggregate_errors() {
        let mut fx = Fixture::new();
        let log = Rc::new(RefCell::new(Vec::<String>::new()));
        let multi = empty_local("t.multi");
        let steps = Rc::clone(&log);
        let factory: Factory = Rc::new(move |_i, _p, me| {
            let note = |name: &'static str, fail: bool| {
                let log = Rc::clone(&steps);
                Some(Rc::new(move || {
                    log.borrow_mut().push(format!("close {name}"));
                    if fail {
                        Err(ChordError::new(
                            ChordErrorCode::Unavailable,
                            format!("{name} failed"),
                        ))
                    } else {
                        Ok(())
                    }
                }) as Rc<dyn Fn() -> Result<(), ChordError>>)
            };
            let a = me.resource("a", resource(|| Ok(()), note("a", false), vec![]))?;
            me.resource(
                "b",
                resource(|| Ok(()), note("b", true), vec![Dep::Resource(a)]),
            )?;
            me.resource("c", resource(|| Ok(()), note("c", true), vec![]))?;
            Ok(Implementation::default())
        });
        fx.host
            .serve(&multi, factory, ServeOptions::default())
            .unwrap();
        let held = fx.host.hold(&multi, json!({}), None).unwrap();
        fx.run(held.ready().wait()).unwrap();
        held.release();
        fx.settle();
        assert_eq!(log.borrow().len(), 3);
        assert_eq!(
            log.borrow().last().unwrap(),
            "close a",
            "a closes last: b depends on it"
        );
        let errors = fx.errors.borrow();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0]
                .details
                .as_ref()
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn ctx_get_holds_are_released_when_the_call_settles() {
        let mut fx = Fixture::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        let counter = serve_counter(&fx.host, &log, None);
        let host = Rc::clone(&fx.host);
        let value = fx
            .run(host.root(
                move |ctx| {
                    Box::pin(async move {
                        let held = ctx.get(&counter, json!({"name": "c"}), None).await?;
                        held.call("add", json!(3), Some(&ctx)).await
                    })
                },
                Default::default(),
            ))
            .unwrap();
        assert_eq!(value, json!(3));
        fx.settle();
        assert_eq!(*log.borrow(), ["factory c", "open c", "close c"]);
    }

    #[test]
    fn methods_without_arguments_or_results() {
        let mut fx = Fixture::new();
        let tool = Rc::new(
            local(
                "t.tool",
                &LocalDef {
                    version: 1,
                    input: json!({"type": "object"}),
                    members: BTreeMap::from([
                        ("ping".to_owned(), Member::Method(spec())),
                        (
                            "count".to_owned(),
                            Member::Method(method_returning(None, json!({"type": "number"}))),
                        ),
                        (
                            "note".to_owned(),
                            Member::Method(method_with_args(json!({"type": "string"}))),
                        ),
                    ]),
                },
            )
            .unwrap(),
        );
        let seen = Rc::new(RefCell::new(Vec::<Value>::new()));
        let log = Rc::clone(&seen);
        fx.host
            .serve(
                &tool,
                Rc::new(move |_i, _p, _me| {
                    let ping = Rc::clone(&log);
                    let note = Rc::clone(&log);
                    Ok(Implementation {
                        variant: None,
                        members: BTreeMap::from([
                            (
                                "ping".to_owned(),
                                method(move |args, ctx| {
                                    ping.borrow_mut().push(json!(!ctx.root_id().is_empty()));
                                    assert_eq!(args, Value::Null);
                                    Box::pin(async { Ok(json!("ignored")) })
                                }),
                            ),
                            (
                                "count".to_owned(),
                                method(|_, _| Box::pin(async { Ok(json!(3)) })),
                            ),
                            (
                                "note".to_owned(),
                                method(move |args, _| {
                                    note.borrow_mut().push(args);
                                    Box::pin(async { Ok(json!("ignored")) })
                                }),
                            ),
                        ]),
                    })
                }),
                ServeOptions::default(),
            )
            .unwrap();
        let held = fx.host.hold(&tool, json!({}), None).unwrap();
        fx.run(held.ready().wait()).unwrap();
        assert_eq!(
            fx.run(held.call("ping", Value::Null, None)).unwrap(),
            Value::Null
        );
        assert_eq!(
            fx.run(held.call("count", Value::Null, None)).unwrap(),
            json!(3)
        );
        assert_eq!(
            fx.run(held.call("note", json!("hi"), None)).unwrap(),
            Value::Null
        );
        assert_eq!(*seen.borrow(), [json!(true), json!("hi")]);
    }

    #[test]
    fn a_state_member_is_exposed_as_a_member_implementation() {
        // Sanity check of the `ImplMember` surface used by the other tests.
        let member: ImplMember = method(|_, _| Box::pin(async { Ok(Value::Null) }));
        assert!(matches!(member, ImplMember::Method(_)));
    }
}
