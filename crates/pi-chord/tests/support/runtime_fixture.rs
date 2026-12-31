//! Shared fixture for the runtime tests: a host on a local pool with a manual
//! clock, and helpers to build the usual test contracts.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::rc::Rc;

use futures::executor::LocalPool;
use pi_chord::runtime::contract::Contract;
use pi_chord::runtime::contract::{
    host_named, local, method_returning, remote, LocalDef, Member, RemoteDef, VariantDef,
};
use pi_chord::runtime::declare::{ResourceDeclaration, ResourceValue};
use pi_chord::runtime::errors::ChordError;
use pi_chord::runtime::host::{create_host, HostImpl, HostOptions};
use pi_chord::runtime::object::{Ctx, SelfDecl, StateInitial};
use pi_chord::runtime::sched::{Clock, Runtime, TestClock};
use pi_chord::runtime::service::{Factory, ImplMember, Implementation, MethodFn, ServeOptions};
use serde_json::{json, Value};

pub struct Fixture {
    pub pool: LocalPool,
    pub clock: Rc<TestClock>,
    pub host: Rc<HostImpl>,
    pub errors: Rc<RefCell<Vec<ChordError>>>,
}

impl Fixture {
    pub fn new() -> Self {
        Self::named("host")
    }

    pub fn named(name: &str) -> Self {
        let pool = LocalPool::new();
        let clock = TestClock::new();
        let runtime = Runtime::new(Rc::clone(&clock) as Rc<dyn Clock>, Rc::new(pool.spawner()));
        let errors = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&errors);
        let mut options = HostOptions::new(name, json!({"kind": "host"}), runtime);
        options.on_error = Some(Rc::new(move |error| sink.borrow_mut().push(error)));
        let host = create_host(options);
        Self {
            pool,
            clock,
            host,
            errors,
        }
    }

    /// Drives the pool until `future` completes.
    pub fn run<F: Future>(&mut self, future: F) -> F::Output {
        self.pool.run_until(future)
    }

    /// Runs everything that can run without time passing.
    pub fn settle(&mut self) {
        self.pool.run_until_stalled();
    }
}

pub fn method(
    f: impl Fn(Value, Ctx) -> futures::future::LocalBoxFuture<'static, Result<Value, ChordError>>
        + 'static,
) -> ImplMember {
    ImplMember::Method(Rc::new(f) as MethodFn)
}

pub fn counter_contract() -> Rc<Contract> {
    Rc::new(
        local(
            "t.counter",
            &LocalDef {
                version: 1,
                input: json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}),
                members: BTreeMap::from([
                    (
                        "count".to_owned(),
                        Member::State(json!({"type":"object","properties":{"n":{"type":"number"}},"required":["n"]})),
                    ),
                    (
                        "add".to_owned(),
                        Member::Method(method_returning(Some(json!({"type":"number"})), json!({"type":"number"}))),
                    ),
                ]),
            },
        )
        .unwrap(),
    )
}

pub fn serve_counter(
    host: &Rc<HostImpl>,
    log: &Rc<RefCell<Vec<String>>>,
    linger: Option<f64>,
) -> Rc<Contract> {
    let contract = counter_contract();
    let log = Rc::clone(log);
    let factory: Factory = Rc::new(
        move |input: &Value, _principal: &Value, me: &mut SelfDecl| {
            let name = input["name"].as_str().unwrap().to_owned();
            log.borrow_mut().push(format!("factory {name}"));
            let count = me.state(
                "count",
                json!({"type":"object","properties":{"n":{"type":"number"}},"required":["n"]}),
                StateInitial::Value(json!({"n": 0})),
                Default::default(),
            )?;
            let open_log = Rc::clone(&log);
            let close_log = Rc::clone(&log);
            let open_name = name.clone();
            let close_name = name.clone();
            me.resource(
                "conn",
                ResourceDeclaration {
                    version: 1,
                    deps: vec![],
                    exclusive: false,
                    open: Rc::new(move |_signal| {
                        let log = Rc::clone(&open_log);
                        let name = open_name.clone();
                        Box::pin(async move {
                            log.borrow_mut().push(format!("open {name}"));
                            Ok(Rc::new(name) as ResourceValue)
                        })
                    }),
                    close: Some(Rc::new(move |_value| {
                        let log = Rc::clone(&close_log);
                        let name = close_name.clone();
                        Box::pin(async move {
                            log.borrow_mut().push(format!("close {name}"));
                            Ok(())
                        })
                    })),
                },
            )?;
            let source = Rc::clone(&count);
            Ok(Implementation {
                variant: None,
                members: BTreeMap::from([
                    ("count".to_owned(), ImplMember::State(count.clone())),
                    (
                        "add".to_owned(),
                        method(move |args, ctx| {
                            let count = Rc::clone(&source);
                            Box::pin(async move {
                                let delta = args.as_i64().unwrap_or(0);
                                count.change(&ctx, |draft| {
                                    draft["n"] = json!(draft["n"].as_i64().unwrap_or(0) + delta);
                                })?;
                                Ok(count_value(&count))
                            })
                        }),
                    ),
                ]),
            })
        },
    );
    host.serve(
        &contract,
        factory,
        ServeOptions {
            linger,
            ..Default::default()
        },
    )
    .unwrap();
    contract
}

fn count_value(cell: &Rc<pi_chord::runtime::cell::Cell>) -> Value {
    use pi_chord::runtime::types::Readable;
    cell.value().unwrap()["n"].clone()
}

pub fn remote_counter_contract() -> Rc<Contract> {
    Rc::new(
        remote(
            "t.rcounter",
            &RemoteDef {
                version: 1,
                input: json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}),
                host: host_named("host").unwrap(),
                variants: BTreeMap::from([(
                    "default".to_owned(),
                    VariantDef {
                        state: BTreeMap::from([("count".to_owned(), json!({"type":"number"}))]),
                        methods: BTreeMap::new(),
                    },
                )]),
            },
        )
        .unwrap(),
    )
}
