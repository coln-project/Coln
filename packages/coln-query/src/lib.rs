#![allow(dead_code, unused_variables, rustdoc::private_intra_doc_links)]

// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

pub mod api;
mod error;
mod frontend;
mod host;
mod optimizer;
mod pipeline;
mod program;
mod relational;
mod scalarial;
#[cfg(feature = "test-utils")]
mod test_utils;
mod typing;
mod utils;

#[cfg(test)]
mod test {
    use super::*;
    use crate::{
        error::QueryEngineError,
        host::{
            expr::{
                AssignExpr, BinaryExpr, CallExpr, Expr, FunctionExpr, GetIndexExpr, Literal,
                LiteralExpr, TupleExpr, VarExpr,
            },
            operator::Operator,
            stmt::{BlockStmt, ExprStmt, Stmt, VarStmt},
            variable::Value,
        },
        pipeline::Pipeline,
        relational::{
            Runtime,
            expr::{
                Aggregate, AggregateExpr, AliasExpr, AntiJoinExpr, CartesianProductExpr,
                ConstantExpr, DifferenceExpr, DistinctExpr, EquiJoinExpr, Extremum,
                FixedPointIterExpr, Multiplicity, OutputExpr, OutputKind, ProjectionExpr, RelExpr,
                SelectionExpr, SinkId, SourceExpr, SourceId, UnionExpr,
            },
            incremental::dbsp::{ZWeight, zset},
            relation::{TupleValue, ZRowInt},
            schema::TableSchema,
        },
        scalarial::{ScalarType, ScalarTypedValue},
        test_utils::{
            TestProgram, UnitRel, person_profession_data, rows, rows_with_weight, table_schema,
        },
    };
    use ::dbsp::{IndexedZSetReader, OrdZSet};
    use test_utils::{EdgeRel, InputRel, PersonRel, PlainRel, PredRel, ProfessionRel, SetRel};

    /// Tap the relation held by the variable `name` as a named runtime output,
    /// reusing the variable name as the output's [`SinkId`]. The resulting
    /// statement replaces the old "last value is output" idiom.
    fn output_stmt(name: &str) -> Stmt {
        Stmt::from(ExprStmt {
            expr: Expr::from(OutputExpr {
                relation: Expr::from(VarExpr::new(name)),
                id: SinkId::from(name),
                kind: OutputKind::Channel,
            }),
        })
    }

    /// A fixed point over the single accumulator `accumulator` with `schema`,
    /// whose step is the union of `base` and `recursive`, the latter reading the
    /// accumulator. Evaluates to the accumulator's relation, read straight out
    /// of the 1-tuple the fixed point evaluates to.
    fn self_recursion(accumulator: &str, schema: TableSchema, base: Expr, recursive: Expr) -> Expr {
        Expr::from(GetIndexExpr {
            target: Expr::from(FixedPointIterExpr {
                accumulators: vec![(accumulator.to_string(), schema)],
                step: BlockStmt {
                    stmts: vec![Stmt::from(ExprStmt {
                        expr: Expr::from(TupleExpr {
                            elements: vec![Expr::from(UnionExpr {
                                relations: vec![base, recursive],
                            })],
                        }),
                    })],
                },
            }),
            index: Expr::from(LiteralExpr::from(0_u64)),
        })
    }

    /// The schema of a relation of `node: u64`, named `name`.
    fn node_schema(name: &str) -> TableSchema {
        table_schema(name, [("node", ScalarType::U64)], [])
    }

    // A function with two parameters which adds two values.
    fn add_func_expr() -> Expr {
        Expr::from(FunctionExpr {
            parameters: vec!["a".to_string(), "b".to_string()],
            body: BlockStmt {
                stmts: vec![Stmt::from(ExprStmt {
                    expr: Expr::from(BinaryExpr {
                        operator: Operator::Addition,
                        left: Expr::from(VarExpr::new("a")),
                        right: Expr::from(VarExpr::new("b")),
                    }),
                })],
            },
        })
    }

    #[test]
    fn test_variable_init_assign() -> Result<(), QueryEngineError> {
        // Initialization evaluates to the initialized value.
        let initialization = vec![Stmt::from(VarStmt {
            name: "a".to_string(),
            initializer: Some(Expr::from(LiteralExpr {
                value: Literal::U64(1),
            })),
        })];
        assert_eq!(Pipeline::run(initialization)?.unwrap(), Value::U64(1));

        // Reassignment evaluates to the assigned value.
        let reassignment = vec![
            Stmt::from(VarStmt {
                name: "a".to_string(),
                initializer: Some(Expr::from(LiteralExpr {
                    value: Literal::U64(1),
                })),
            }),
            Stmt::from(ExprStmt {
                expr: Expr::from(AssignExpr::new(
                    "a",
                    Expr::from(LiteralExpr {
                        value: Literal::U64(2),
                    }),
                )),
            }),
        ];
        assert_eq!(Pipeline::run(reassignment)?.unwrap(), Value::U64(2));

        Ok(())
    }

    #[test]
    fn test_function_declarations() -> Result<(), QueryEngineError> {
        let anonymous_function = vec![Stmt::from(ExprStmt {
            expr: add_func_expr(),
        })];

        let named_function = vec![Stmt::from(VarStmt {
            name: "add".to_string(),
            initializer: Some(add_func_expr()),
        })];

        let result = Pipeline::run(anonymous_function)?.unwrap();
        assert_eq!(format!("{result}"), "<anonymous fn(a, b)>");

        let result = Pipeline::run(named_function)?.unwrap();
        assert_eq!(format!("{result}"), "<fn add(a, b)>");

        Ok(())
    }

    #[test]
    fn test_function_call() -> Result<(), QueryEngineError> {
        let function_call = vec![
            Stmt::from(VarStmt {
                name: "add".to_string(),
                initializer: Some(add_func_expr()),
            }),
            Stmt::from(ExprStmt {
                expr: Expr::from(CallExpr {
                    callee: Expr::from(VarExpr::new("add")),
                    arguments: vec![
                        Expr::from(LiteralExpr {
                            value: Literal::U64(1),
                        }),
                        Expr::from(LiteralExpr {
                            value: Literal::U64(2),
                        }),
                    ],
                }),
            }),
        ];

        let result = Pipeline::run(function_call)?.unwrap();
        assert_eq!(Value::U64(3), result);

        Ok(())
    }

    #[test]
    fn test_selection_and_projection() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "add".to_string(),
                initializer: Some(add_func_expr()),
            }),
            Stmt::from(VarStmt {
                name: "constant".to_string(),
                initializer: Some(Expr::from(LiteralExpr {
                    value: Literal::U64(1),
                })),
            }),
            Stmt::from(VarStmt {
                name: "selected".to_string(),
                initializer: Some(Expr::from(SelectionExpr {
                    condition: Expr::from(BinaryExpr {
                        // Just to demonstrate logical operators.
                        // A `weight >= 2` is the outcome.
                        operator: Operator::Or,
                        left: Expr::from(BinaryExpr {
                            operator: Operator::Greater,
                            left: Expr::from(VarExpr::new("weight")),
                            // Just to demonstrate that we can call a function defined
                            // at the buildtime context from the runtime context.
                            right: Expr::from(CallExpr {
                                callee: Expr::from(VarExpr::new("add")),
                                arguments: vec![
                                    Expr::from(VarExpr::new("constant")),
                                    Expr::from(LiteralExpr {
                                        value: Literal::U64(1),
                                    }),
                                ],
                            }),
                        }),
                        right: Expr::from(BinaryExpr {
                            operator: Operator::Equal,
                            left: Expr::from(VarExpr::new("weight")),
                            right: Expr::from(LiteralExpr::from(2_u64)),
                        }),
                    }),
                    relation: Expr::from(SourceExpr::new(EdgeRel::id())),
                })),
            }),
            output_stmt("selected"),
            Stmt::from(VarStmt {
                name: "projected".to_string(),
                initializer: Some(Expr::from(ProjectionExpr {
                    relation: Expr::from(VarExpr::new("selected")),
                    attributes: ["from", "to", "weight"]
                        .into_iter()
                        .map(|name| (name.to_string(), Expr::from(VarExpr::new(name))))
                        .chain([(
                            // Here we create an entirely new column.
                            "product_from_to".to_string(),
                            Expr::from(BinaryExpr {
                                operator: Operator::Multiplication,
                                left: Expr::from(VarExpr::new("from")),
                                right: Expr::from(VarExpr::new("to")),
                            }),
                        )])
                        .collect(),
                })),
            }),
            output_stmt("projected"),
        ];
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))?;

        const STEPS: usize = 3;

        let mut edges_data = ([
            [
                EdgeRel::new(0, 1, 1),
                EdgeRel::new(1, 2, 2),
                EdgeRel::new(2, 3, 3),
            ]
            .map(|e| (e, 2))
            .into_iter()
            .collect(),
            [
                EdgeRel::new(3, 4, 1),
                EdgeRel::new(4, 5, 2),
                EdgeRel::new(5, 6, 3),
            ]
            .map(|e| (e, 1))
            .into_iter()
            .collect(),
            [
                EdgeRel::new(0, 1, 1),
                EdgeRel::new(1, 2, 2),
                EdgeRel::new(2, 3, 3),
            ]
            .map(|e| (e, -1))
            .into_iter()
            .collect(),
        ] as [Vec<(EdgeRel, ZWeight)>; STEPS])
            .into_iter();

        let mut selected_output = ([
            zset! {
                tuple!(1_u64, 2_u64, 2_u64, true) => 2,
                tuple!(2_u64, 3_u64, 3_u64, true) => 2,
            },
            zset! {
                tuple!(4_u64, 5_u64, 2_u64, true) => 1,
                tuple!(5_u64, 6_u64, 3_u64, true) => 1,
            },
            zset! {
                tuple!(1_u64, 2_u64, 2_u64, true) => -1,
                tuple!(2_u64, 3_u64, 3_u64, true) => -1,
            },
        ] as [OrdZSet<TupleValue>; STEPS])
            .into_iter();

        let mut projected_output = ([
            zset! {
                tuple!(1_u64, 2_u64, 2_u64, 2_u64) => 2,
                tuple!(2_u64, 3_u64, 3_u64, 6_u64) => 2,
            },
            zset! {
                tuple!(4_u64, 5_u64, 2_u64, 20_u64) => 1,
                tuple!(5_u64, 6_u64, 3_u64, 30_u64) => 1,
            },
            zset! {
                tuple!(1_u64, 2_u64, 2_u64, 2_u64) => -1,
                tuple!(2_u64, 3_u64, 3_u64, 6_u64) => -1,
            },
        ] as [OrdZSet<TupleValue>; STEPS])
            .into_iter();

        for _ in 1..=STEPS {
            assert!(rt.feed(&EdgeRel::id(), rows(edges_data.next().unwrap()))?);
            rt.commit()?;
            assert_eq!(
                rt.output(&SinkId::from("selected"))?
                    .debug_view(false)
                    .to_zset(),
                selected_output.next().unwrap()
            );
            assert_eq!(
                rt.output(&SinkId::from("projected"))?
                    .debug_view(false)
                    .to_zset(),
                projected_output.next().unwrap()
            );
        }

        Ok(())
    }

    /// An [`OutputKind::Cli`] tap is a pass-through debug node: it prints the
    /// tapped relation to the CLI on every commit (run with `--nocapture` to see
    /// it) while leaving the relation untouched for downstream operators. Here a
    /// Cli tap sits on an intermediate `deduped`, which is then consumed further
    /// downstream; the downstream [`OutputKind::Channel`] output must still be
    /// correct, proving the tap is transparent.
    ///
    /// Note: printing a Cli tap drains its own read handle (the print calls
    /// `concat()`), so a Cli tap is print-only — use a [`OutputKind::Channel`]
    /// output to read rows back programmatically.
    #[test]
    fn test_cli_output_tap() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "deduped".to_string(),
                initializer: Some(Expr::from(DistinctExpr {
                    relation: Expr::from(VarExpr::new("edges")),
                })),
            }),
            // Debug tap in the middle of the plan: prints on every commit.
            Stmt::from(ExprStmt {
                expr: Expr::from(OutputExpr {
                    relation: Expr::from(VarExpr::new("deduped")),
                    id: SinkId::from("deduped_trace"),
                    kind: OutputKind::Cli,
                }),
            }),
            // A downstream consumer of the tapped relation, exposed as a channel.
            Stmt::from(VarStmt {
                name: "downstream".to_string(),
                initializer: Some(Expr::from(DistinctExpr {
                    relation: Expr::from(VarExpr::new("deduped")),
                })),
            }),
            output_stmt("downstream"),
        ];
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))?;
        assert!(rt.feed(&EdgeRel::id(), rows_with_weight([EdgeRel::new(0, 1, 5)], 1),)?);
        rt.commit()?;
        // The Cli tap did not disturb the flow: the downstream channel is correct.
        // `Edge` carries an implicit `active` column (defaults to `true`).
        assert_eq!(
            rt.output(&SinkId::from("downstream"))?
                .debug_view(false)
                .to_zset(),
            zset! { tuple!(0_u64, 1_u64, 5_u64, true) => 1 }
        );
        // Reading the Cli tap by name fails loudly instead of returning drained,
        // empty data.
        let err = rt
            .output(&SinkId::from("deduped_trace"))
            .expect_err("reading a print-only Cli tap must error");
        assert!(
            err.to_string().contains("print-only"),
            "expected a print-only error, got: {err}"
        );
        Ok(())
    }

    /// The two views of an output agree on the rows and differ in what they
    /// show: the debug view puts the key columns next to the values, the
    /// regular one reports the columns a query sees.
    #[test]
    fn test_output_views() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
            }),
            output_stmt("edges"),
        ];
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))?;
        assert!(rt.feed(&EdgeRel::id(), rows_with_weight([EdgeRel::new(0, 1, 5)], 1))?);
        rt.commit()?;
        let output = rt.output(&SinkId::from("edges"))?;

        // Nothing is hidden in this relation, so both views carry the same rows.
        assert_eq!(output.view().to_zrows().count(), 1);
        assert_eq!(output.view().to_zset(), output.debug_view(false).to_zset());

        // Only the debug table names the key columns.
        let table = output.view().to_cli_table()?.to_string();
        let debug_table = output.debug_view(true).to_cli_table()?.to_string();
        assert!(table.contains("zweight") && !table.contains("[key]"));
        assert!(debug_table.contains("[key] from") && debug_table.contains("[value] weight"));

        Ok(())
    }

    /// Output names must be unique across the whole plan, regardless of kind.
    /// A `Cli` tap and a `Channel` output cannot share a name.
    #[test]
    fn test_duplicate_output_names_rejected() {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "deduped".to_string(),
                initializer: Some(Expr::from(DistinctExpr {
                    relation: Expr::from(VarExpr::new("edges")),
                })),
            }),
            Stmt::from(ExprStmt {
                expr: Expr::from(OutputExpr {
                    relation: Expr::from(VarExpr::new("deduped")),
                    id: SinkId::from("dup"),
                    kind: OutputKind::Cli,
                }),
            }),
            Stmt::from(ExprStmt {
                expr: Expr::from(OutputExpr {
                    relation: Expr::from(VarExpr::new("deduped")),
                    id: SinkId::from("dup"),
                    kind: OutputKind::Channel,
                }),
            }),
        ];
        let Err(err) =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))
        else {
            panic!("duplicate output names must be rejected at build time");
        };
        println!("{err}");
        assert!(
            err.to_string().contains("duplicate output name"),
            "expected a duplicate-name error, got: {err}"
        );
    }

    #[test]
    fn source_no_catalog_describes_is_rejected_at_build_time() {
        // A source leaf only *names* its relation, so a plan can name one the
        // catalog says nothing about. That is caught up front, before the
        // backend builds anything, and the error names the offending source
        // rather than surfacing later as an input that was never wired.
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
            }),
            output_stmt("edges"),
        ];
        let Err(err) = Pipeline::incremental().runtime(&mut TestProgram::new(plan, [])) else {
            panic!("a source the catalog does not describe must be rejected");
        };
        assert!(
            err.to_string().contains("edge"),
            "expected the error to name the unknown source, got: {err}"
        );
    }

    /// This simulates checking a rule with an empty antecedent. For the empty
    /// antecedent, a relation containing only one unit tuple (a 0-tuple with no
    /// fields) is used ("unit"). This unit relation behavee exactly like a
    /// source that was fed the unit tuple once and never touched again.
    #[test]
    fn empty_tuple_behavior_with_a_constant_unit_relation() -> anyhow::Result<()> {
        const CONS_REL_1: &str = "cons_rel_1";
        const CONS_REL_2: &str = "cons_rel_2";

        let plan = vec![
            Stmt::from(VarStmt {
                name: "unit".to_string(),
                initializer: Some(Expr::from(ConstantExpr::unit())),
            }),
            Stmt::from(VarStmt {
                name: "cons_rel_1".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(CONS_REL_1))),
            }),
            Stmt::from(VarStmt {
                name: "cons_rel_2".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(CONS_REL_2))),
            }),
            Stmt::from(VarStmt {
                name: "joined".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(VarExpr::new("cons_rel_1")),
                    right: Expr::from(VarExpr::new("cons_rel_2")),
                    on: vec![],
                    attributes: None,
                })),
            }),
            Stmt::from(VarStmt {
                name: "antijoin".to_string(),
                initializer: Some(Expr::from(OutputExpr {
                    id: SinkId::from("antijoin"),
                    kind: OutputKind::Channel,
                    relation: Expr::from(AntiJoinExpr {
                        left: Expr::from(VarExpr::new("unit")),
                        right: Expr::from(VarExpr::new("joined")),
                        on: vec![],
                    }),
                })),
            }),
        ];

        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            plan,
            [
                UnitRel::named_schema(CONS_REL_1),
                UnitRel::named_schema(CONS_REL_2),
            ],
        ))?;

        let cons_rel_1_data = [
            vec![
                (UnitRel::new_unit_tuple(), 1),
                (UnitRel::new_unit_tuple(), 1),
                (UnitRel::new_unit_tuple(), 1),
            ], // 3 entries
            vec![(UnitRel::new_unit_tuple(), -3)], // 0 entries
            vec![(UnitRel::new_unit_tuple(), 1)],  // 1 entry
            vec![],                                // 1 entry
            vec![],                                // 1 entry
            vec![],                                // 1 entry
        ];

        let cons_rel_2_data = [
            vec![(UnitRel::new_unit_tuple(), 1)],  // 1 entry
            vec![],                                // 1 entry
            vec![(UnitRel::new_unit_tuple(), 1)],  // 2 entries
            vec![(UnitRel::new_unit_tuple(), -3)], // -1 entries
            vec![(UnitRel::new_unit_tuple(), 1)],  // 0 entries
            vec![(UnitRel::new_unit_tuple(), 1)],  // 1 entry
        ];

        let expected_antijoin_output = [
            zset! {},               // no violation
            zset! {tuple!() => 1},  // a violation
            zset! {tuple!() => -1}, // violation retracted
            zset! {tuple!() => 1},  // a new violation
            zset! {},               // still a violation
            zset! {tuple!() => -1}, // violation retracted
        ];

        for (step, ((cons_rel_1_data, cons_rel_2_data), expected_output)) in cons_rel_1_data
            .into_iter()
            .zip(cons_rel_2_data)
            .zip(expected_antijoin_output)
            .enumerate()
        {
            assert!(rt.feed(&SourceId::from(CONS_REL_1), rows(cons_rel_1_data))?);
            assert!(rt.feed(&SourceId::from(CONS_REL_2), rows(cons_rel_2_data))?);

            rt.commit()?;

            let antijoin = rt.output(&SinkId::from("antijoin"))?;
            print!(
                "ANTIJOIN in {step}\n{}",
                antijoin.debug_view(true).to_cli_table()?
            );
            assert_eq!(antijoin.debug_view(false).to_zset(), expected_output);
        }
        Ok(())
    }

    /// This tests what "static bag" means to an incremental backend:
    /// The multiplicities arrive as one delta in the first transaction,
    /// and every later transaction reports no change. This is truthful to the
    /// definition, as the relation's *contents* stay what the plan says,
    /// so its *changes* are empty from then on.
    ///
    /// A plan with no sources at all, incidentally: a constant needs nothing
    /// bound to it.
    #[test]
    fn a_constant_relation_delivers_its_multiplicities_once() -> anyhow::Result<()> {
        let constant = ConstantExpr::new(
            table_schema("digits", [("d", ScalarType::U64)], []),
            [
                (tuple!(1u64), Multiplicity::new(2).expect("two copies")),
                (tuple!(2u64), Multiplicity::ONE),
            ],
        )?;

        let plan = vec![Stmt::from(VarStmt {
            name: "digits".to_string(),
            initializer: Some(Expr::from(OutputExpr {
                id: SinkId::from("digits"),
                kind: OutputKind::Channel,
                relation: Expr::from(constant),
            })),
        })];

        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(plan, []))?;
        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("digits"))?
                .debug_view(false)
                .to_zset(),
            zset! {tuple!(1u64) => 2, tuple!(2u64) => 1},
        );

        rt.commit()?;
        assert_eq!(
            rt.output(&SinkId::from("digits"))?
                .debug_view(false)
                .to_zset(),
            zset! {},
            "a constant relation never changes, so it has no further deltas"
        );
        Ok(())
    }

    #[test]
    fn test_standard_join() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "person".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(PersonRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "profession".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(ProfessionRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "joined".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("person")),
                        alias: "pers".to_string(),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("profession")),
                        alias: "prof".to_string(),
                    }),
                    // TODO: Shall we force aliasing here? Technically,
                    // it isn't required because the left attribute only
                    // operates on the left relation and the right
                    // attribute only operates on the right relation.
                    on: vec![(
                        Expr::from(VarExpr::new("profession_id")),
                        Expr::from(VarExpr::new("profession_id")),
                    )],
                    // attributes: None,
                    attributes: Some(
                        // Here, we filter out the duplicated profession_id
                        // column that occurs after the join.
                        [
                            ("person_id", "pers.person_id"),
                            ("person_name", "pers.name"),
                            ("age", "pers.age"),
                            ("profession_id", "prof.profession_id"),
                            ("profession_name", "prof.name"),
                        ]
                        .into_iter()
                        .map(|(name, identifier)| {
                            (name.to_string(), Expr::from(VarExpr::new(identifier)))
                        })
                        .collect(),
                    ),
                })),
            }),
            output_stmt("joined"),
        ];
        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            plan,
            [PersonRel::schema(), ProfessionRel::schema()],
        ))?;

        for (person_step, profession_step) in person_profession_data() {
            assert!(rt.feed(&PersonRel::id(), rows_with_weight(person_step, 1))?);
            assert!(rt.feed(&ProfessionRel::id(), rows_with_weight(profession_step, 1),)?);

            rt.commit()?;

            assert_eq!(
                rt.output(&SinkId::from("joined"))?
                    .debug_view(false)
                    .to_zset(),
                zset! {
                    tuple!(0_u64, "Alice", 20_u64, 0_u64, "Engineer") => 1,
                    tuple!(2_u64, "Charlie", 40_u64, 0_u64, "Engineer") => 1,
                    tuple!(1_u64, "Bob", 30_u64, 1_u64, "Doctor") => 1,
                }
            );
        }

        Ok(())
    }

    #[test]
    fn test_cartesian_product() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "person".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(PersonRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "profession".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(ProfessionRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "joined".to_string(),
                initializer: Some(Expr::from(CartesianProductExpr::new(
                    Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("person")),
                        alias: "pers".to_string(),
                    }),
                    Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("profession")),
                        alias: "prof".to_string(),
                    }),
                    None,
                ))),
            }),
            output_stmt("joined"),
        ];
        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            plan,
            [PersonRel::schema(), ProfessionRel::schema()],
        ))?;

        for (person_step, profession_step) in person_profession_data() {
            assert!(rt.feed(&PersonRel::id(), rows_with_weight(person_step, 1))?);
            assert!(rt.feed(&ProfessionRel::id(), rows_with_weight(profession_step, 1),)?);

            rt.commit()?;

            assert_eq!(
                rt.output(&SinkId::from("joined"))?
                    .debug_view(false)
                    .to_zset(),
                zset! {
                    tuple!(0_u64, "Alice", 20_u64, 0_u64, 0_u64, "Engineer") => 1,
                    tuple!(0_u64, "Alice", 20_u64, 0_u64, 1_u64, "Doctor") => 1,
                    tuple!(1_u64, "Bob", 30_u64, 1_u64, 0_u64, "Engineer") => 1,
                    tuple!(1_u64, "Bob", 30_u64, 1_u64, 1_u64, "Doctor") => 1,
                    tuple!(2_u64, "Charlie", 40_u64, 0_u64, 0_u64, "Engineer") => 1,
                    tuple!(2_u64, "Charlie", 40_u64, 0_u64, 1_u64, "Doctor") => 1,
                }
            );
        }

        Ok(())
    }

    #[test]
    fn test_self_join() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "len_1".to_string(),
                initializer: Some(Expr::from(ProjectionExpr {
                    relation: Expr::from(VarExpr::new("edges")),
                    attributes: ["from", "to"]
                        .into_iter()
                        .map(|name| (name.to_string(), Expr::from(VarExpr::new(name))))
                        .chain(
                            [
                                ("cumulated_weight", Expr::from(VarExpr::new("weight"))),
                                (
                                    "hopcount",
                                    Expr::from(LiteralExpr {
                                        value: Literal::U64(1),
                                    }),
                                ),
                            ]
                            .map(|(name, expr)| (name.to_string(), expr)),
                        )
                        .collect(),
                })),
            }),
            Stmt::from(VarStmt {
                name: "len_2".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("len_1")),
                        alias: "cur".to_string(),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("edges")),
                        alias: "next".to_string(),
                    }),
                    on: vec![(
                        Expr::from(VarExpr::new("to")),
                        Expr::from(VarExpr::new("from")),
                    )],
                    attributes: Some(
                        [
                            ("start", Expr::from(VarExpr::new("cur.from"))),
                            ("end", Expr::from(VarExpr::new("next.to"))),
                            (
                                "cumulated_weight",
                                Expr::from(BinaryExpr {
                                    operator: Operator::Addition,
                                    left: Expr::from(VarExpr::new("cur.cumulated_weight")),
                                    right: Expr::from(VarExpr::new("next.weight")),
                                }),
                            ),
                            (
                                "hopcount",
                                Expr::from(BinaryExpr {
                                    operator: Operator::Addition,
                                    left: Expr::from(VarExpr::new("cur.hopcount")),
                                    right: Expr::from(LiteralExpr {
                                        value: Literal::U64(1),
                                    }),
                                }),
                            ),
                        ]
                        .into_iter()
                        .map(|(name, expr)| (name.to_string(), expr))
                        .collect(),
                    ),
                })),
            }),
            Stmt::from(VarStmt {
                name: "len_3".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("len_2")),
                        alias: "cur".to_string(),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("edges")),
                        alias: "next".to_string(),
                    }),
                    on: vec![(
                        Expr::from(VarExpr::new("end")),
                        Expr::from(VarExpr::new("from")),
                    )],
                    attributes: Some(
                        [
                            ("start", Expr::from(VarExpr::new("cur.start"))),
                            ("end", Expr::from(VarExpr::new("next.to"))),
                            (
                                "cumulated_weight",
                                Expr::from(BinaryExpr {
                                    operator: Operator::Addition,
                                    left: Expr::from(VarExpr::new("cur.cumulated_weight")),
                                    right: Expr::from(VarExpr::new("next.weight")),
                                }),
                            ),
                            (
                                "hopcount",
                                Expr::from(BinaryExpr {
                                    operator: Operator::Addition,
                                    left: Expr::from(VarExpr::new("cur.hopcount")),
                                    right: Expr::from(LiteralExpr {
                                        value: Literal::U64(1),
                                    }),
                                }),
                            ),
                        ]
                        .into_iter()
                        .map(|(name, expr)| (name.to_string(), expr))
                        .collect(),
                    ),
                })),
            }),
            Stmt::from(VarStmt {
                name: "len_4".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("len_3")),
                        alias: "cur".to_string(),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("edges")),
                        alias: "next".to_string(),
                    }),
                    on: vec![(
                        Expr::from(VarExpr::new("end")),
                        Expr::from(VarExpr::new("from")),
                    )],
                    attributes: Some(
                        [
                            ("start", Expr::from(VarExpr::new("cur.start"))),
                            ("end", Expr::from(VarExpr::new("next.to"))),
                            (
                                "cumulated_weight",
                                Expr::from(BinaryExpr {
                                    operator: Operator::Addition,
                                    left: Expr::from(VarExpr::new("cur.cumulated_weight")),
                                    right: Expr::from(VarExpr::new("next.weight")),
                                }),
                            ),
                            (
                                "hopcount",
                                Expr::from(BinaryExpr {
                                    operator: Operator::Addition,
                                    left: Expr::from(VarExpr::new("cur.hopcount")),
                                    right: Expr::from(LiteralExpr {
                                        value: Literal::U64(1),
                                    }),
                                }),
                            ),
                        ]
                        .into_iter()
                        .map(|(name, expr)| (name.to_string(), expr))
                        .collect(),
                    ),
                })),
            }),
            Stmt::from(VarStmt {
                name: "full_closure".to_string(),
                initializer: Some(Expr::from(UnionExpr {
                    relations: ["len_1", "len_2", "len_3", "len_4"]
                        .into_iter()
                        .map(|name| Expr::from(VarExpr::new(name)))
                        .collect(),
                })),
            }),
            output_stmt("full_closure"),
        ];
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))?;

        let init_data = [
            EdgeRel::new(0, 1, 1),
            // This edge is omitted: Edge::new(1, 2, 1),
            EdgeRel::new(2, 3, 2),
            EdgeRel::new(3, 4, 2),
        ];

        assert!(rt.feed(&EdgeRel::id(), rows_with_weight(init_data, 1))?);

        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("full_closure"))?
                .debug_view(false)
                .to_zset(),
            zset! {
                tuple!(0_u64, 1_u64, 1_u64, 1_u64) => 1,
                tuple!(2_u64, 3_u64, 2_u64, 1_u64) => 1,
                tuple!(2_u64, 4_u64, 4_u64, 2_u64) => 1,
                tuple!(3_u64, 4_u64, 2_u64, 1_u64) => 1,
            }
        );

        let extra_data = [EdgeRel::new(1, 2, 1)];

        assert!(rt.feed(&EdgeRel::id(), rows_with_weight(extra_data, 1))?);

        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("full_closure"))?
                .debug_view(false)
                .to_zset(),
            zset! {
                tuple!(0_u64, 2_u64, 2_u64, 2_u64) => 1,
                tuple!(1_u64, 2_u64, 1_u64, 1_u64) => 1,
                tuple!(0_u64, 3_u64, 4_u64, 3_u64) => 1,
                tuple!(1_u64, 3_u64, 3_u64, 2_u64) => 1,
                tuple!(0_u64, 4_u64, 6_u64, 4_u64) => 1,
                tuple!(1_u64, 4_u64, 5_u64, 3_u64) => 1,
            }
        );

        Ok(())
    }

    #[test]
    fn test_iteration() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(ProjectionExpr {
                    relation: Expr::from(SourceExpr::new(EdgeRel::id())),
                    attributes: ["from", "to", "weight"]
                        .into_iter()
                        .map(|name| (name.to_string(), Expr::from(VarExpr::new(name))))
                        .collect(),
                })),
            }),
            Stmt::from(VarStmt {
                name: "base".to_string(),
                initializer: Some(Expr::from(ProjectionExpr {
                    relation: Expr::from(VarExpr::new("edges")),
                    attributes: ["from", "to"]
                        .into_iter()
                        .map(|name| (name.to_string(), Expr::from(VarExpr::new(name))))
                        .chain(
                            [
                                ("cumulated_weight", Expr::from(VarExpr::new("weight"))),
                                (
                                    "hopcount",
                                    Expr::from(LiteralExpr {
                                        value: Literal::U64(1),
                                    }),
                                ),
                            ]
                            .map(|(name, expr)| (name.to_string(), expr)),
                        )
                        .collect(),
                })),
            }),
            Stmt::from(VarStmt {
                name: "closure".to_string(),
                initializer: Some(self_recursion(
                    // `edges` is referenced in the step below and is auto-bridged
                    // into the iteration — no explicit imports needed.
                    "accumulator",
                    table_schema(
                        "accumulator",
                        [
                            ("from", ScalarType::U64),
                            ("to", ScalarType::U64),
                            ("cumulated_weight", ScalarType::U64),
                            ("hopcount", ScalarType::U64),
                        ],
                        [],
                    ),
                    Expr::from(VarExpr::new("base")),
                    Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("accumulator")),
                            alias: "cur".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("edges")),
                            alias: "next".to_string(),
                        }),
                        on: vec![(
                            Expr::from(VarExpr::new("to")),
                            Expr::from(VarExpr::new("from")),
                        )],
                        attributes: Some(
                            [
                                ("start", Expr::from(VarExpr::new("cur.from"))),
                                ("end", Expr::from(VarExpr::new("next.to"))),
                                (
                                    "cumulated_weight",
                                    Expr::from(BinaryExpr {
                                        operator: Operator::Addition,
                                        left: Expr::from(VarExpr::new("cur.cumulated_weight")),
                                        right: Expr::from(VarExpr::new("next.weight")),
                                    }),
                                ),
                                (
                                    "hopcount",
                                    Expr::from(BinaryExpr {
                                        operator: Operator::Addition,
                                        left: Expr::from(VarExpr::new("cur.hopcount")),
                                        right: Expr::from(LiteralExpr {
                                            value: Literal::U64(1),
                                        }),
                                    }),
                                ),
                            ]
                            .into_iter()
                            .map(|(name, expr)| (name.to_string(), expr))
                            .collect(),
                        ),
                    }),
                )),
            }),
            output_stmt("closure"),
        ];
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))?;

        let init_data = [
            EdgeRel::new(0, 1, 1),
            EdgeRel::new(1, 2, 1),
            EdgeRel::new(2, 3, 2),
            EdgeRel::new(3, 4, 2),
        ];

        assert!(rt.feed(&EdgeRel::id(), rows_with_weight(init_data, 1))?);

        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("closure"))?
                .debug_view(false)
                .to_zset(),
            zset! {
                tuple!(0_u64, 1_u64, 1_u64, 1_u64) => 1,
                tuple!(0_u64, 2_u64, 2_u64, 2_u64) => 1,
                tuple!(1_u64, 2_u64, 1_u64, 1_u64) => 1,
                tuple!(0_u64, 3_u64, 4_u64, 3_u64) => 1,
                tuple!(1_u64, 3_u64, 3_u64, 2_u64) => 1,
                tuple!(2_u64, 3_u64, 2_u64, 1_u64) => 1,
                tuple!(0_u64, 4_u64, 6_u64, 4_u64) => 1,
                tuple!(1_u64, 4_u64, 5_u64, 3_u64) => 1,
                tuple!(2_u64, 4_u64, 4_u64, 2_u64) => 1,
                tuple!(3_u64, 4_u64, 2_u64, 1_u64) => 1,
            }
        );

        Ok(())
    }

    /// Reachability from the seed nodes in `plain` over `edges`,
    /// arithmetic-free. Shared between the incremental run and its
    /// batch twin below.
    fn reachability_plan() -> Vec<Stmt> {
        vec![
            // base = the seed node ids from `plain`, as a single `node` column.
            Stmt::from(VarStmt {
                name: "base".to_string(),
                initializer: Some(Expr::from(ProjectionExpr {
                    relation: Expr::from(SourceExpr::new(PlainRel::id())),
                    attributes: vec![("node".to_string(), Expr::from(VarExpr::new("a")))],
                })),
            }),
            Stmt::from(VarStmt {
                name: "reachable".to_string(),
                initializer: Some(self_recursion(
                    "reachable",
                    node_schema("reachable"),
                    Expr::from(VarExpr::new("base")),
                    Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("reachable")),
                            alias: "cur".to_string(),
                        }),
                        // `edges` used inline in the step — its only use.
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(SourceExpr::new(EdgeRel::id())),
                            alias: "edge".to_string(),
                        }),
                        on: vec![(
                            Expr::from(VarExpr::new("node")),
                            Expr::from(VarExpr::new("from")),
                        )],
                        attributes: Some(vec![(
                            "node".to_string(),
                            Expr::from(VarExpr::new("edge.to")),
                        )]),
                    }),
                )),
            }),
            output_stmt("reachable"),
        ]
    }

    #[test]
    fn constant_leaf_inside_fixed_point_step_is_bridged() -> anyhow::Result<()> {
        // The same reachability as `source_leaf_inside_fixed_point_step_is_bridged`,
        // with both relations carried by the plan instead of fed: the seed
        // outside the step, the edges *only* inside it. A constant is
        // loop-invariant, so it is wired at the root and `delta0`'d into the
        // nested circuit exactly as a source or an outer variable is.
        //
        // A plan with no sources at all, hence nothing to feed before the commit.
        let seed = ConstantExpr::set(
            table_schema("seed", [("node", ScalarType::U64)], []),
            [tuple!(0_u64)],
        )?;
        let edges = ConstantExpr::set(
            table_schema(
                "edges",
                [("from", ScalarType::U64), ("to", ScalarType::U64)],
                [],
            ),
            [
                tuple!(0_u64, 1_u64),
                tuple!(1_u64, 2_u64),
                tuple!(2_u64, 3_u64),
            ],
        )?;

        let plan = vec![
            Stmt::from(VarStmt {
                name: "base".to_string(),
                initializer: Some(Expr::from(seed)),
            }),
            Stmt::from(VarStmt {
                name: "reachable".to_string(),
                initializer: Some(self_recursion(
                    "reachable",
                    node_schema("reachable"),
                    Expr::from(VarExpr::new("base")),
                    Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("reachable")),
                            alias: "cur".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(edges),
                            alias: "edge".to_string(),
                        }),
                        on: vec![(
                            Expr::from(VarExpr::new("node")),
                            Expr::from(VarExpr::new("from")),
                        )],
                        attributes: Some(vec![(
                            "node".to_string(),
                            Expr::from(VarExpr::new("edge.to")),
                        )]),
                    }),
                )),
            }),
            output_stmt("reachable"),
        ];

        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(plan, []))?;
        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("reachable"))?
                .debug_view(false)
                .to_zset(),
            zset! {
                tuple!(0_u64) => 1,
                tuple!(1_u64) => 1,
                tuple!(2_u64) => 1,
                tuple!(3_u64) => 1,
            }
        );

        Ok(())
    }

    #[test]
    fn source_leaf_inside_fixed_point_step_is_bridged() -> Result<(), anyhow::Error> {
        // A `SourceExpr` referenced *only* inside a step body is legal: the
        // backend wires its root input and `delta0`s it into the nested circuit,
        // exactly as it would an outer variable — no explicit imports needed.
        // This computes reachability: starting from the seed nodes in `plain`,
        // follow `edges` transitively. `edges` appears nowhere but the step, so
        // this exercises wiring a source's root input for a step-only source.
        let plan = reachability_plan();

        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            plan,
            [PlainRel::schema(), EdgeRel::schema()],
        ))?;

        // Seed node 0; edges 0->1->2->3.
        assert!(rt.feed(&PlainRel::id(), rows([(PlainRel::new(0, 0, 0), 1)]),)?);
        assert!(rt.feed(
            &EdgeRel::id(),
            rows_with_weight(
                [
                    EdgeRel::new(0, 1, 1),
                    EdgeRel::new(1, 2, 1),
                    EdgeRel::new(2, 3, 1)
                ],
                1,
            ),
        )?);
        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("reachable"))?
                .debug_view(false)
                .to_zset(),
            zset! {
                tuple!(0_u64) => 1,
                tuple!(1_u64) => 1,
                tuple!(2_u64) => 1,
                tuple!(3_u64) => 1,
            }
        );

        Ok(())
    }

    /// The nodes one edge away from the nodes in the relation `from`, as a
    /// single `node` column.
    fn successors(from: &str) -> Expr {
        Expr::from(EquiJoinExpr {
            left: Expr::from(AliasExpr {
                relation: Expr::from(VarExpr::new(from)),
                alias: "cur".to_string(),
            }),
            right: Expr::from(AliasExpr {
                relation: Expr::from(SourceExpr::new(EdgeRel::id())),
                alias: "edge".to_string(),
            }),
            on: vec![(
                Expr::from(VarExpr::new("node")),
                Expr::from(VarExpr::new("from")),
            )],
            attributes: Some(vec![(
                "node".to_string(),
                Expr::from(VarExpr::new("edge.to")),
            )]),
        })
    }

    /// Two-colouring a graph by mutual recursion, the plan twin of DBSP's
    /// `recursive_dynamic` example: the seed nodes in `plain` are red, the
    /// successors of a red node are blue, and those of a blue node are red.
    /// The seed nodes are `seed`, which the step reads as an outer relation.
    ///
    /// `steps` are the step's statements, the last of which is to yield the
    /// accumulators' next values. A fixed point yields sets, so a node both
    /// seeded and derived red is reported once without a distinct.
    fn colouring_plan(steps: Vec<Stmt>) -> Vec<Stmt> {
        let colour = |name: &str, index: u64| {
            Stmt::from(VarStmt {
                name: name.to_string(),
                initializer: Some(Expr::from(GetIndexExpr {
                    target: Expr::from(VarExpr::new("colours")),
                    index: Expr::from(LiteralExpr::from(index)),
                })),
            })
        };
        vec![
            Stmt::from(VarStmt {
                name: "seed".to_string(),
                initializer: Some(Expr::from(ProjectionExpr {
                    relation: Expr::from(SourceExpr::new(PlainRel::id())),
                    attributes: vec![("node".to_string(), Expr::from(VarExpr::new("a")))],
                })),
            }),
            Stmt::from(VarStmt {
                name: "colours".to_string(),
                initializer: Some(Expr::from(FixedPointIterExpr {
                    accumulators: vec![
                        ("red".to_string(), node_schema("red")),
                        ("blue".to_string(), node_schema("blue")),
                    ],
                    step: BlockStmt { stmts: steps },
                })),
            }),
            colour("red", 0),
            colour("blue", 1),
            output_stmt("red"),
            output_stmt("blue"),
        ]
    }

    /// The colouring's actual step: each colour is the successors of the other,
    /// and red holds the seed nodes, too.
    fn colouring_steps() -> Vec<Stmt> {
        vec![
            Stmt::from(VarStmt {
                name: "next_red".to_string(),
                initializer: Some(Expr::from(UnionExpr {
                    relations: vec![Expr::from(VarExpr::new("seed")), successors("blue")],
                })),
            }),
            Stmt::from(VarStmt {
                name: "next_blue".to_string(),
                initializer: Some(successors("red")),
            }),
            Stmt::from(ExprStmt {
                expr: Expr::from(TupleExpr {
                    elements: vec![
                        Expr::from(VarExpr::new("next_red")),
                        Expr::from(VarExpr::new("next_blue")),
                    ],
                }),
            }),
        ]
    }

    #[test]
    fn mutually_recursive_relations_reach_their_joint_fixed_point() -> Result<(), anyhow::Error> {
        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            colouring_plan(colouring_steps()),
            [PlainRel::schema(), EdgeRel::schema()],
        ))?;
        assert!(rt.feed(&PlainRel::id(), rows([(PlainRel::new(0, 0, 0), 1)]))?);
        // Feeds `edges`, commits, and reads both colours' deltas.
        let mut commit = |edges: &[(u64, u64)]| -> Result<_, anyhow::Error> {
            let edges = edges.iter().map(|&(from, to)| EdgeRel::new(from, to, 1));
            assert!(rt.feed(&EdgeRel::id(), rows_with_weight(edges, 1))?);
            rt.commit()?;
            let red = rt.output(&SinkId::from("red"))?.debug_view(false).to_zset();
            let blue = rt
                .output(&SinkId::from("blue"))?
                .debug_view(false)
                .to_zset();
            Ok((red, blue))
        };

        // 0 -> 1 -> 2 -> 3 -> 4, seeded red at 0: the colours alternate.
        let (red, blue) = commit(&[(0, 1), (1, 2), (2, 3), (3, 4)])?;
        assert_eq!(
            red,
            zset! { tuple!(0_u64) => 1, tuple!(2_u64) => 1, tuple!(4_u64) => 1 }
        );
        assert_eq!(blue, zset! { tuple!(1_u64) => 1, tuple!(3_u64) => 1 });

        // 2 -> 5 -> 0 closes an even cycle, which only colours 5.
        let (red, blue) = commit(&[(2, 5), (5, 0)])?;
        assert_eq!(red, zset! {});
        assert_eq!(blue, zset! { tuple!(5_u64) => 1 });

        // 4 -> 0 closes an odd cycle: every node ends up in both colours, which
        // is only reached by going around both relations repeatedly.
        let (red, blue) = commit(&[(4, 0)])?;
        assert_eq!(
            red,
            zset! { tuple!(1_u64) => 1, tuple!(3_u64) => 1, tuple!(5_u64) => 1 }
        );
        assert_eq!(
            blue,
            zset! { tuple!(0_u64) => 1, tuple!(2_u64) => 1, tuple!(4_u64) => 1 }
        );

        Ok(())
    }

    #[test]
    fn a_step_may_index_into_an_outer_tuple() -> Result<(), anyhow::Error> {
        // `colours` holds the fixed point's tuple; `nested` wraps it once more,
        // so the step below reaches `blue` two tuples deep. Both are root values
        // the step reads only by indexing, so each element has to be bridged
        // into the step's nested circuit before the union may use it.
        let index = |target: Expr, index: u64| {
            Expr::from(GetIndexExpr {
                target,
                index: Expr::from(LiteralExpr::from(index)),
            })
        };
        let mut plan = colouring_plan(colouring_steps());
        plan.extend([
            Stmt::from(VarStmt {
                name: "nested".to_string(),
                initializer: Some(Expr::from(TupleExpr {
                    elements: vec![
                        Expr::from(VarExpr::new("colours")),
                        Expr::from(VarExpr::new("seed")),
                    ],
                })),
            }),
            // The nodes reachable from a blue node, blue ones included.
            Stmt::from(VarStmt {
                name: "from_blue".to_string(),
                initializer: Some(Expr::from(DistinctExpr {
                    relation: self_recursion(
                        "reach",
                        node_schema("reach"),
                        index(index(Expr::from(VarExpr::new("nested")), 0), 1),
                        successors("reach"),
                    ),
                })),
            }),
            output_stmt("from_blue"),
        ]);
        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            plan,
            [PlainRel::schema(), EdgeRel::schema()],
        ))?;
        assert!(rt.feed(&PlainRel::id(), rows([(PlainRel::new(0, 0, 0), 1)]))?);
        // 0 -> 1 -> 2 -> 3 -> 4, seeded red at 0: 1 and 3 are blue.
        let edges = [(0, 1), (1, 2), (2, 3), (3, 4)];
        let edges = edges.iter().map(|&(from, to)| EdgeRel::new(from, to, 1));
        assert!(rt.feed(&EdgeRel::id(), rows_with_weight(edges, 1))?);
        rt.commit()?;

        assert_eq!(
            rt.output(&SinkId::from("from_blue"))?
                .debug_view(false)
                .to_zset(),
            zset! {
                tuple!(1_u64) => 1,
                tuple!(2_u64) => 1,
                tuple!(3_u64) => 1,
                tuple!(4_u64) => 1,
            }
        );

        Ok(())
    }

    #[test]
    fn a_step_must_yield_one_relation_per_accumulator() {
        let mut steps = colouring_steps();
        steps.pop();
        steps.push(Stmt::from(ExprStmt {
            expr: Expr::from(TupleExpr {
                elements: vec![Expr::from(VarExpr::new("next_red"))],
            }),
        }));
        let error = Pipeline::incremental()
            .runtime(&mut TestProgram::new(
                colouring_plan(steps),
                [PlainRel::schema(), EdgeRel::schema()],
            ))
            .expect_err("a step yielding a 1-tuple for two accumulators is rejected");
        assert!(
            format!("{error:#}").contains("evaluates to a 1-tuple, but there are 2 accumulators"),
            "{error:#}"
        );
    }

    #[test]
    fn accumulators_must_be_named_apart() {
        let mut plan = colouring_plan(colouring_steps());
        let Stmt::Var(colours) = &mut plan[1] else {
            unreachable!("the second statement binds the fixed point")
        };
        let Some(Expr::Relational(RelExpr::FixedPointIter(fixed_point))) = &mut colours.initializer
        else {
            unreachable!("`colours` is bound to a fixed point")
        };
        fixed_point.accumulators[1].0 = "red".to_string();
        let error = Pipeline::incremental()
            .runtime(&mut TestProgram::new(
                plan,
                [PlainRel::schema(), EdgeRel::schema()],
            ))
            .expect_err("two accumulators named `red` are rejected");
        assert!(
            format!("{error:#}").contains("declares the accumulator 'red' more than once"),
            "{error:#}"
        );
    }

    /// The reachability plan on the batch backend, cross-checked against
    /// the incremental run. The first commit from empty state makes the
    /// incremental delta equal the full state, so both engines must
    /// produce exactly the same rows.
    #[test]
    fn batch_reachability_matches_incremental() -> Result<(), anyhow::Error> {
        let seed = || [(PlainRel::new(0, 0, 0), 1)];
        let edges = || {
            [
                EdgeRel::new(0, 1, 1),
                EdgeRel::new(1, 2, 1),
                EdgeRel::new(2, 3, 1),
            ]
        };
        let schemas = || [PlainRel::schema(), EdgeRel::schema()];

        let mut batch =
            Pipeline::batch().runtime(&mut TestProgram::new(reachability_plan(), schemas()))?;
        assert!(batch.feed(&PlainRel::id(), rows(seed()))?);
        assert!(batch.feed(&EdgeRel::id(), rows_with_weight(edges(), 1))?);
        batch.commit()?;
        let snapshot = batch.output(&SinkId::from("reachable"))?;
        assert_eq!(snapshot.columns(), ["node"]);
        assert_eq!(snapshot.len(), 4);
        assert!(!snapshot.is_empty());

        let mut incremental = Pipeline::incremental()
            .runtime(&mut TestProgram::new(reachability_plan(), schemas()))?;
        assert!(incremental.feed(&PlainRel::id(), rows(seed()))?);
        assert!(incremental.feed(&EdgeRel::id(), rows_with_weight(edges(), 1))?);
        incremental.commit()?;

        let expected = zset! {
            tuple!(0_u64) => 1,
            tuple!(1_u64) => 1,
            tuple!(2_u64) => 1,
            tuple!(3_u64) => 1,
        };
        assert_eq!(snapshot.to_debug_zset(), expected);
        assert_eq!(
            incremental
                .output(&SinkId::from("reachable"))?
                .view()
                .to_zset(),
            expected
        );
        Ok(())
    }

    /// A plain u64 join through the whole batch pipeline, cross-checked
    /// against the incremental backend.
    #[test]
    fn batch_join_matches_incremental() -> Result<(), anyhow::Error> {
        let plan = || {
            vec![
                Stmt::from(VarStmt {
                    name: "edges".to_string(),
                    initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
                }),
                Stmt::from(VarStmt {
                    name: "two_hops".to_string(),
                    initializer: Some(Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("edges")),
                            alias: "h1".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("edges")),
                            alias: "h2".to_string(),
                        }),
                        on: vec![(
                            Expr::from(VarExpr::new("to")),
                            Expr::from(VarExpr::new("from")),
                        )],
                        attributes: Some(vec![
                            ("start".to_string(), Expr::from(VarExpr::new("h1.from"))),
                            ("mid".to_string(), Expr::from(VarExpr::new("h1.to"))),
                            ("end".to_string(), Expr::from(VarExpr::new("h2.to"))),
                        ]),
                    })),
                }),
                output_stmt("two_hops"),
            ]
        };
        let data = || {
            [
                EdgeRel::new(0, 1, 1),
                EdgeRel::new(1, 2, 1),
                EdgeRel::new(5, 6, 1),
            ]
        };

        let mut batch =
            Pipeline::batch().runtime(&mut TestProgram::new(plan(), [EdgeRel::schema()]))?;
        assert!(batch.feed(&EdgeRel::id(), rows_with_weight(data(), 1))?);
        batch.commit()?;

        let mut incremental =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan(), [EdgeRel::schema()]))?;
        assert!(incremental.feed(&EdgeRel::id(), rows_with_weight(data(), 1))?);
        incremental.commit()?;

        let expected = zset! { tuple!(0_u64, 1_u64, 2_u64) => 1 };
        assert_eq!(
            batch.output(&SinkId::from("two_hops"))?.to_debug_zset(),
            expected
        );
        assert_eq!(
            incremental
                .output(&SinkId::from("two_hops"))?
                .view()
                .to_zset(),
            expected
        );
        Ok(())
    }

    /// The standard join, persons and professions with string names, on
    /// the batch backend. After every step the full state must equal the
    /// incremental output.
    #[test]
    fn batch_standard_join_matches_incremental() -> Result<(), anyhow::Error> {
        let plan = || {
            vec![
                Stmt::from(VarStmt {
                    name: "person".to_string(),
                    initializer: Some(Expr::from(SourceExpr::new(PersonRel::id()))),
                }),
                Stmt::from(VarStmt {
                    name: "profession".to_string(),
                    initializer: Some(Expr::from(SourceExpr::new(ProfessionRel::id()))),
                }),
                Stmt::from(VarStmt {
                    name: "joined".to_string(),
                    initializer: Some(Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("person")),
                            alias: "pers".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("profession")),
                            alias: "prof".to_string(),
                        }),
                        on: vec![(
                            Expr::from(VarExpr::new("profession_id")),
                            Expr::from(VarExpr::new("profession_id")),
                        )],
                        attributes: Some(
                            [
                                ("person_id", "pers.person_id"),
                                ("person_name", "pers.name"),
                                ("age", "pers.age"),
                                ("profession_id", "prof.profession_id"),
                                ("profession_name", "prof.name"),
                            ]
                            .into_iter()
                            .map(|(name, identifier)| {
                                (name.to_string(), Expr::from(VarExpr::new(identifier)))
                            })
                            .collect(),
                        ),
                    })),
                }),
                output_stmt("joined"),
            ]
        };
        let schemas = || [PersonRel::schema(), ProfessionRel::schema()];
        let mut batch = Pipeline::batch().runtime(&mut TestProgram::new(plan(), schemas()))?;
        let mut incremental =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan(), schemas()))?;

        let steps = person_profession_data()
            .into_iter()
            .zip(person_profession_data());
        for ((persons, professions), (persons_again, professions_again)) in steps {
            assert!(batch.feed(&PersonRel::id(), rows_with_weight(persons, 1))?);
            assert!(batch.feed(&ProfessionRel::id(), rows_with_weight(professions, 1))?);
            batch.commit()?;
            assert!(incremental.feed(&PersonRel::id(), rows_with_weight(persons_again, 1))?);
            assert!(
                incremental.feed(&ProfessionRel::id(), rows_with_weight(professions_again, 1))?
            );
            incremental.commit()?;

            let snapshot = batch.output(&SinkId::from("joined"))?;
            assert_eq!(
                snapshot.columns(),
                [
                    "person_id",
                    "person_name",
                    "age",
                    "profession_id",
                    "profession_name"
                ]
            );
            let expected = zset! {
                tuple!(0_u64, "Alice", 20_u64, 0_u64, "Engineer") => 1,
                tuple!(2_u64, "Charlie", 40_u64, 0_u64, "Engineer") => 1,
                tuple!(1_u64, "Bob", 30_u64, 1_u64, "Doctor") => 1,
            };
            assert_eq!(snapshot.to_debug_zset(), expected);
            assert_eq!(
                incremental
                    .output(&SinkId::from("joined"))?
                    .debug_view(false)
                    .to_zset(),
                expected
            );
        }
        Ok(())
    }

    /// Every scalar type the plan knows, except null, flows through feed,
    /// a selection on a string literal, and output unchanged, on both
    /// backends.
    #[test]
    fn batch_carries_every_scalar_type() -> Result<(), anyhow::Error> {
        use crate::host::expr::{BinaryExpr, Literal, LiteralExpr};
        use crate::host::operator::Operator;
        use crate::relational::expr::{SelectionExpr, SourceId};
        use crate::relational::schema::{Column, EntityRef, TableSchema};
        use crate::scalarial::ScalarType;

        let schema = || {
            TableSchema::new(
                EntityRef::from("cells"),
                vec![
                    Column::new("id", ScalarType::U64),
                    Column::new("delta", ScalarType::I64),
                    Column::new("label", ScalarType::String),
                    Column::new("flag", ScalarType::Bool),
                    Column::new("initial", ScalarType::Char),
                ],
                vec![],
            )
        };
        let plan = || {
            vec![
                Stmt::from(VarStmt {
                    name: "cells".to_string(),
                    initializer: Some(Expr::from(SourceExpr::new(SourceId::from("cells")))),
                }),
                Stmt::from(VarStmt {
                    name: "picked".to_string(),
                    initializer: Some(Expr::from(SelectionExpr {
                        relation: Expr::from(VarExpr::new("cells")),
                        condition: Expr::from(BinaryExpr {
                            operator: Operator::Equal,
                            left: Expr::from(VarExpr::new("label")),
                            right: Expr::from(LiteralExpr {
                                value: Literal::String("b".to_string()),
                            }),
                        }),
                    })),
                }),
                output_stmt("picked"),
            ]
        };
        let data = || {
            [
                tuple!(1_u64, -5_i64, "a", true, 'x'),
                tuple!(2_u64, 7_i64, "b", false, 'y'),
                tuple!(3_u64, -1_i64, "b", true, 'z'),
            ]
            .into_iter()
            .map(|row| ZRowInt::new(1, row).expect("non-zero zweight"))
            .collect::<Vec<_>>()
        };
        let expected = zset! {
            tuple!(2_u64, 7_i64, "b", false, 'y') => 1,
            tuple!(3_u64, -1_i64, "b", true, 'z') => 1,
        };

        let mut batch = Pipeline::batch().runtime(&mut TestProgram::new(plan(), [schema()]))?;
        assert!(batch.feed(&SourceId::from("cells"), data())?);
        batch.commit()?;
        let snapshot = batch.output(&SinkId::from("picked"))?;
        assert_eq!(
            snapshot.columns(),
            ["id", "delta", "label", "flag", "initial"]
        );
        assert_eq!(snapshot.to_debug_zset(), expected);

        let mut incremental =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan(), [schema()]))?;
        assert!(incremental.feed(&SourceId::from("cells"), data())?);
        incremental.commit()?;
        assert_eq!(
            incremental
                .output(&SinkId::from("picked"))?
                .debug_view(false)
                .to_zset(),
            expected
        );
        Ok(())
    }

    /// Null is the one plan type the batch backend refuses: a null column
    /// fails at build time, a null cell at feed time.
    #[test]
    fn batch_rejects_null() -> Result<(), anyhow::Error> {
        use crate::relational::expr::SourceId;
        use crate::relational::schema::{Column, EntityRef, TableSchema};
        use crate::scalarial::{ScalarType, ScalarTypedValue};

        let plan = || {
            vec![
                Stmt::from(VarStmt {
                    name: "t".to_string(),
                    initializer: Some(Expr::from(SourceExpr::new(SourceId::from("t")))),
                }),
                output_stmt("t"),
            ]
        };
        let with_null_column = TableSchema::new(
            EntityRef::from("t"),
            vec![Column::new("n", ScalarType::Null)],
            vec![],
        );
        let err = Pipeline::batch()
            .runtime(&mut TestProgram::new(plan(), [with_null_column]))
            .err()
            .expect("a null column cannot be built");
        assert!(err.to_string().contains("null"), "got: {err}");

        let uint_column = TableSchema::new(
            EntityRef::from("t"),
            vec![Column::new("n", ScalarType::U64)],
            vec![],
        );
        let mut rt = Pipeline::batch().runtime(&mut TestProgram::new(plan(), [uint_column]))?;
        let null_cell = ZRowInt::new(1, tuple!(())).expect("non-zero zweight");
        let err = rt.feed(&SourceId::from("t"), [null_cell]).unwrap_err();
        assert!(err.to_string().contains("null"), "got: {err}");
        let _ = ScalarTypedValue::Null(());
        Ok(())
    }

    /// One cell of plan type `ty` for the small integer `x`, injective on
    /// the values these tests use (booleans get `0..2`). Not the identity
    /// for any type, so encoding and decoding are both exercised.
    fn typed_cell(ty: ScalarType, x: u64) -> ScalarTypedValue {
        use crate::scalarial::ScalarType;
        match ty {
            ScalarType::U64 => ScalarTypedValue::U64(u64::MAX - x),
            ScalarType::U32 => ScalarTypedValue::U32(u32::MAX - (x as u32)),
            ScalarType::I64 => ScalarTypedValue::I64(x as i64 - 5),
            ScalarType::I32 => ScalarTypedValue::I32(x as i32 - 5),
            ScalarType::Bool => {
                assert!(x < 2, "boolean instances use the domain 0..2");
                ScalarTypedValue::Bool(x == 1)
            }
            ScalarType::Char => {
                ScalarTypedValue::Char(char::from_u32(0x1F600 + x as u32).expect("emoji range"))
            }
            ScalarType::String => ScalarTypedValue::String(format!("wert {x} ß")),
            ScalarType::Null => unreachable!("null is not a stored type"),
        }
    }

    const STORED_TYPES: [ScalarType; 5] = [
        ScalarType::U64,
        ScalarType::I64,
        ScalarType::Bool,
        ScalarType::Char,
        ScalarType::String,
    ];

    /// The table `edge(from: ty, to: ty)`.
    fn typed_edge_schema(ty: ScalarType) -> crate::relational::schema::TableSchema {
        use crate::relational::schema::{Column, EntityRef, TableSchema};
        TableSchema::new(
            EntityRef::from("edge"),
            vec![Column::new("from", ty), Column::new("to", ty)],
            vec![],
        )
    }

    fn typed_edges(ty: ScalarType, pairs: &[(u64, u64)]) -> Vec<ZRowInt> {
        pairs
            .iter()
            .map(|&(a, b)| {
                ZRowInt::new(
                    1,
                    TupleValue {
                        data: vec![typed_cell(ty, a), typed_cell(ty, b)],
                    },
                )
                .expect("non-zero zweight")
            })
            .collect()
    }

    fn typed_pairs_zset(ty: ScalarType, pairs: &[(u64, u64)]) -> OrdZSet<TupleValue> {
        OrdZSet::from_keys(
            (),
            pairs
                .iter()
                .map(|&(a, b)| {
                    ::dbsp::utils::Tup2(
                        TupleValue {
                            data: vec![typed_cell(ty, a), typed_cell(ty, b)],
                        },
                        1,
                    )
                })
                .collect::<Vec<_>>(),
        )
    }

    fn edge_source() -> Expr {
        use crate::relational::expr::SourceId;
        Expr::from(SourceExpr::new(SourceId::from("edge")))
    }

    fn edge_id() -> crate::relational::expr::SourceId {
        crate::relational::expr::SourceId::from("edge")
    }

    /// Two hops along `edge`: `two_hops(start, end)`.
    fn two_hop_plan() -> Vec<Stmt> {
        vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(edge_source()),
            }),
            Stmt::from(VarStmt {
                name: "two_hops".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("edges")),
                        alias: "h1".to_string(),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: Expr::from(VarExpr::new("edges")),
                        alias: "h2".to_string(),
                    }),
                    on: vec![(
                        Expr::from(VarExpr::new("to")),
                        Expr::from(VarExpr::new("from")),
                    )],
                    attributes: Some(vec![
                        ("start".to_string(), Expr::from(VarExpr::new("h1.from"))),
                        ("end".to_string(), Expr::from(VarExpr::new("h2.to"))),
                    ]),
                })),
            }),
            output_stmt("two_hops"),
        ]
    }

    /// The transitive closure of `edge` over `ty` as a fixed point. It is
    /// output without a distinct, because a fixed point yields a set: a pair
    /// both an edge and a longer walk derive is reported once by both backends.
    fn closure_plan(ty: ScalarType) -> Vec<Stmt> {
        vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(edge_source()),
            }),
            Stmt::from(VarStmt {
                name: "closure".to_string(),
                initializer: Some(self_recursion(
                    "cur",
                    typed_edge_schema(ty),
                    Expr::from(VarExpr::new("edges")),
                    Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("cur")),
                            alias: "walk".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("edges")),
                            alias: "step".to_string(),
                        }),
                        on: vec![(
                            Expr::from(VarExpr::new("to")),
                            Expr::from(VarExpr::new("from")),
                        )],
                        attributes: Some(vec![
                            ("from".to_string(), Expr::from(VarExpr::new("walk.from"))),
                            ("to".to_string(), Expr::from(VarExpr::new("step.to"))),
                        ]),
                    }),
                )),
            }),
            output_stmt("closure"),
        ]
    }

    fn two_hops_of(pairs: &[(u64, u64)]) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = pairs
            .iter()
            .flat_map(|&(a, b)| {
                pairs
                    .iter()
                    .filter(move |&&(c, _)| c == b)
                    .map(move |&(_, d)| (a, d))
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    fn closure_of(pairs: &[(u64, u64)]) -> Vec<(u64, u64)> {
        let mut closure: Vec<(u64, u64)> = pairs.to_vec();
        loop {
            let mut next = closure.clone();
            next.extend(two_hops_of(&closure));
            next.sort_unstable();
            next.dedup();
            if next.len() == closure.len() {
                return closure;
            }
            closure = next;
        }
    }

    /// The same two-hop plan over every stored type: the batch state and
    /// the incremental output must both equal the expected pairs.
    #[test]
    fn batch_join_every_type_matches_incremental() -> Result<(), anyhow::Error> {
        for ty in STORED_TYPES {
            let pairs: &[(u64, u64)] = if ty == ScalarType::Bool {
                &[(0, 1), (1, 1)]
            } else {
                &[(0, 1), (1, 2), (2, 3), (3, 1), (4, 4)]
            };
            let expected = typed_pairs_zset(ty, &two_hops_of(pairs));
            assert!(!expected.is_empty());

            let mut batch = Pipeline::batch().runtime(&mut TestProgram::new(
                two_hop_plan(),
                [typed_edge_schema(ty)],
            ))?;
            assert!(batch.feed(&edge_id(), typed_edges(ty, pairs))?);
            batch.commit()?;
            let snapshot = batch.output(&SinkId::from("two_hops"))?;
            assert_eq!(snapshot.columns(), ["start", "end"]);
            assert_eq!(snapshot.to_debug_zset(), expected, "batch over {ty}");

            let mut incremental = Pipeline::incremental().runtime(&mut TestProgram::new(
                two_hop_plan(),
                [typed_edge_schema(ty)],
            ))?;
            assert!(incremental.feed(&edge_id(), typed_edges(ty, pairs))?);
            incremental.commit()?;
            assert_eq!(
                incremental
                    .output(&SinkId::from("two_hops"))?
                    .debug_view(false)
                    .to_zset(),
                expected,
                "incremental over {ty}"
            );
        }
        Ok(())
    }

    /// The same fixed point over every stored type, on both backends.
    #[test]
    fn batch_fixed_point_every_type_matches_incremental() -> Result<(), anyhow::Error> {
        for ty in STORED_TYPES {
            // A fork (0 → 2 directly and via 1) and a self loop: pairs with
            // several derivations, which only a set semantics reports once.
            let pairs: &[(u64, u64)] = if ty == ScalarType::Bool {
                &[(0, 1), (1, 1)]
            } else {
                &[(0, 1), (1, 2), (0, 2), (2, 3), (3, 3)]
            };
            let expected = typed_pairs_zset(ty, &closure_of(pairs));

            let mut batch = Pipeline::batch().runtime(&mut TestProgram::new(
                closure_plan(ty),
                [typed_edge_schema(ty)],
            ))?;
            assert!(batch.feed(&edge_id(), typed_edges(ty, pairs))?);
            batch.commit()?;
            assert_eq!(
                batch.output(&SinkId::from("closure"))?.to_debug_zset(),
                expected,
                "batch over {ty}"
            );

            let mut incremental = Pipeline::incremental().runtime(&mut TestProgram::new(
                closure_plan(ty),
                [typed_edge_schema(ty)],
            ))?;
            assert!(incremental.feed(&edge_id(), typed_edges(ty, pairs))?);
            incremental.commit()?;
            assert_eq!(
                incremental
                    .output(&SinkId::from("closure"))?
                    .debug_view(false)
                    .to_zset(),
                expected,
                "incremental over {ty}"
            );
        }
        Ok(())
    }

    /// A fed cell must have its column's type, and a row its schema's
    /// arity; both mismatches fail at feed time, naming the source.
    #[test]
    fn batch_feed_checks_cell_types() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "people".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(PersonRel::id()))),
            }),
            output_stmt("people"),
        ];
        let mut rt =
            Pipeline::batch().runtime(&mut TestProgram::new(plan, [PersonRel::schema()]))?;

        let wrong_type = ZRowInt::new(1, tuple!("zero", "Alice", 20_u64, 0_u64)).expect("non-zero");
        let err = rt.feed(&PersonRel::id(), [wrong_type]).unwrap_err();
        assert!(err.to_string().contains("expected uint"), "got: {err}");
        assert!(err.to_string().contains("person"), "got: {err}");

        let wrong_arity = ZRowInt::new(1, tuple!(0_u64, "Alice")).expect("non-zero");
        let err = rt.feed(&PersonRel::id(), [wrong_arity]).unwrap_err();
        assert!(err.to_string().contains("columns"), "got: {err}");
        Ok(())
    }

    /// Reading an output before any commit is an error, and feeding a
    /// source the plan does not use reports `false` instead of failing.
    #[test]
    fn batch_output_requires_commit() -> Result<(), anyhow::Error> {
        let plan = vec![
            Stmt::from(VarStmt {
                name: "edges".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(EdgeRel::id()))),
            }),
            output_stmt("edges"),
        ];
        let mut rt = Pipeline::batch().runtime(&mut TestProgram::new(plan, [EdgeRel::schema()]))?;
        assert!(!rt.feed(&PlainRel::id(), rows([(PlainRel::new(0, 0, 0), 1)]))?);
        let err = rt.output(&SinkId::from("edges")).unwrap_err();
        assert!(err.to_string().contains("commit"), "got: {err}");
        Ok(())
    }

    #[test]
    fn test_mvr_store_crdt() -> Result<(), anyhow::Error> {
        let plan = vec![
            // Inputs start.
            Stmt::from(VarStmt {
                name: "pred".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(PredRel::id()))),
            }),
            Stmt::from(VarStmt {
                name: "set".to_string(),
                initializer: Some(Expr::from(SourceExpr::new(SetRel::id()))),
            }),
            // Inputs end.
            Stmt::from(VarStmt {
                name: "overwritten".to_string(),
                initializer: Some(Expr::from(DistinctExpr {
                    relation: Expr::from(ProjectionExpr {
                        relation: Expr::from(VarExpr::new("pred")),
                        attributes: [("RepId", "FromRepId"), ("Ctr", "FromCtr")]
                            .into_iter()
                            .map(|(name, origin)| {
                                (name.to_string(), Expr::from(VarExpr::new(origin)))
                            })
                            .collect(),
                    }),
                })),
            }),
            Stmt::from(VarStmt {
                name: "overwrites".to_string(),
                initializer: Some(Expr::from(DistinctExpr {
                    relation: Expr::from(ProjectionExpr {
                        relation: Expr::from(VarExpr::new("pred")),
                        attributes: [("RepId", "ToRepId"), ("Ctr", "ToCtr")]
                            .into_iter()
                            .map(|(name, origin)| {
                                (name.to_string(), Expr::from(VarExpr::new(origin)))
                            })
                            .collect(),
                    }),
                })),
            }),
            Stmt::from(VarStmt {
                name: "isRoot".to_string(),
                initializer: Some(Expr::from(DifferenceExpr {
                    left: Expr::from(ProjectionExpr {
                        relation: Expr::from(VarExpr::new("set")),
                        attributes: ["RepId", "Ctr"]
                            .into_iter()
                            .map(|name| (name.to_string(), Expr::from(VarExpr::new(name))))
                            .collect(),
                    }),
                    right: Expr::from(VarExpr::new("overwrites")),
                })),
            }),
            Stmt::from(VarStmt {
                name: "isLeaf".to_string(),
                initializer: Some(Expr::from(DifferenceExpr {
                    left: Expr::from(ProjectionExpr {
                        relation: Expr::from(VarExpr::new("set")),
                        attributes: ["RepId", "Ctr"]
                            .into_iter()
                            .map(|name| (name.to_string(), Expr::from(VarExpr::new(name))))
                            .collect(),
                    }),
                    right: Expr::from(VarExpr::new("overwritten")),
                })),
            }),
            Stmt::from(VarStmt {
                name: "isCausallyReady".to_string(),
                initializer: Some(self_recursion(
                    // `pred` is referenced in the step below and is auto-bridged
                    // into the iteration — no explicit imports needed.
                    "isCausallyReady",
                    table_schema(
                        "isCausallyReady",
                        [("RepId", ScalarType::U64), ("Ctr", ScalarType::U64)],
                        [],
                    ),
                    Expr::from(VarExpr::new("isRoot")),
                    Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("isCausallyReady")),
                            alias: "cur".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(VarExpr::new("pred")),
                            alias: "next".to_string(),
                        }),
                        on: vec![
                            (
                                Expr::from(VarExpr::new("RepId")),
                                Expr::from(VarExpr::new("FromRepId")),
                            ),
                            (
                                Expr::from(VarExpr::new("Ctr")),
                                Expr::from(VarExpr::new("FromCtr")),
                            ),
                        ],
                        attributes: Some(
                            [
                                ("RepId", Expr::from(VarExpr::new("next.ToRepId"))),
                                ("Ctr", Expr::from(VarExpr::new("next.ToCtr"))),
                            ]
                            .into_iter()
                            .map(|(name, expr)| (name.to_string(), expr))
                            .collect(),
                        ),
                    }),
                )),
            }),
            Stmt::from(VarStmt {
                name: "mvrStore".to_string(),
                initializer: Some(Expr::from(EquiJoinExpr {
                    left: Expr::from(VarExpr::new("isCausallyReady")),
                    right: Expr::from(EquiJoinExpr {
                        left: Expr::from(VarExpr::new("isLeaf")),
                        right: Expr::from(VarExpr::new("set")),
                        on: vec![
                            (
                                Expr::from(VarExpr::new("RepId")),
                                Expr::from(VarExpr::new("RepId")),
                            ),
                            (
                                Expr::from(VarExpr::new("Ctr")),
                                Expr::from(VarExpr::new("Ctr")),
                            ),
                        ],
                        // With `attributes: None` the query does not work because
                        // the fields `rep_id` and `ctr` are both duplicated in
                        // the tuple output. The EquiJoin below then indexes upon
                        // both duplicated fields for its `right` operand
                        // and no join match is found with its `left` operand.
                        // Welcome to the funny world of relational algebra's semantics
                        // under name collisions.
                        attributes: Some(
                            [
                                ("RepId", Expr::from(VarExpr::new("RepId"))),
                                ("Ctr", Expr::from(VarExpr::new("Ctr"))),
                                ("Key", Expr::from(VarExpr::new("Key"))),
                                ("Value", Expr::from(VarExpr::new("Value"))),
                            ]
                            .into_iter()
                            .map(|(name, expr)| (name.to_string(), expr))
                            .collect(),
                        ),
                    }),
                    on: vec![
                        (
                            Expr::from(VarExpr::new("RepId")),
                            Expr::from(VarExpr::new("RepId")),
                        ),
                        (
                            Expr::from(VarExpr::new("Ctr")),
                            Expr::from(VarExpr::new("Ctr")),
                        ),
                    ],
                    attributes: Some(
                        [
                            ("Key", Expr::from(VarExpr::new("Key"))),
                            ("Value", Expr::from(VarExpr::new("Value"))),
                        ]
                        .into_iter()
                        .map(|(name, expr)| (name.to_string(), expr))
                        .collect(),
                    ),
                })),
            }),
            output_stmt("mvrStore"),
        ];
        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(
            plan,
            [PredRel::schema(), SetRel::schema()],
        ))?;

        // The operation history is as follows:
        // In first step (just one root operation setting register with key 1 to
        // value 1):
        //
        // set_0_0(1, 1)
        //
        // In second step (concurrent writes by replica 0 and 1):
        //
        //               ---> set_0_1(1, 2)
        // set_0_0(1, 1)
        //               ---> set_1_0(1, 3)
        //
        // In third step (replica 1 does a "merge" operation overwriting the
        // previous conflict):
        //
        //               ---> set_0_1(1, 2)
        // set_0_0(1, 1)                    ---> set_1_2(1, 4)
        //               ---> set_1_0(1, 3)
        //

        let pred_rel_data = [
            vec![],
            vec![PredRel::new(0, 0, 0, 1), PredRel::new(0, 0, 1, 0)],
            vec![PredRel::new(0, 1, 1, 2), PredRel::new(1, 0, 1, 2)],
        ];

        let set_op_data = [
            vec![SetRel::new(0, 0, 1, 1)],
            vec![SetRel::new(0, 1, 1, 2), SetRel::new(1, 0, 1, 3)],
            vec![SetRel::new(1, 2, 1, 4)],
        ];

        let mut expected = [
            zset! {
                tuple!(1_u64, 1_u64) => 1,
            },
            zset! {
                tuple!(1_u64, 1_u64) => -1,
                tuple!(1_u64, 2_u64) => 1,
                tuple!(1_u64, 3_u64) => 1,
            },
            zset! {
                tuple!(1_u64, 2_u64) => -1,
                tuple!(1_u64, 3_u64) => -1,
                tuple!(1_u64, 4_u64) => 1,
            },
        ]
        .into_iter();

        for (pred_rel_step, set_op_step) in pred_rel_data.into_iter().zip(set_op_data) {
            assert!(rt.feed(&PredRel::id(), rows_with_weight(pred_rel_step, 1))?);
            assert!(rt.feed(&SetRel::id(), rows_with_weight(set_op_step, 1))?);

            rt.commit()?;

            assert_eq!(
                rt.output(&SinkId::from("mvrStore"))?
                    .debug_view(false)
                    .to_zset(),
                expected.next().unwrap()
            );
        }

        Ok(())
    }

    const SALES: &str = "sales";
    const AGGREGATED: &str = "aggregated";

    fn sales_schema() -> crate::relational::schema::TableSchema {
        table_schema(
            SALES,
            [
                ("shop", ScalarType::String),
                ("item", ScalarType::String),
                ("price", ScalarType::I64),
            ],
            [],
        )
    }

    fn sale(shop: &str, item: &str, price: i64, weight: ZWeight) -> ZRowInt {
        ZRowInt::new(weight, tuple!(shop, item, price)).expect("non-zero weight")
    }

    fn var(name: &str) -> Expr {
        Expr::from(VarExpr::new(name))
    }

    /// Outputs `aggregation` of the `sales` source as `aggregated`.
    fn aggregation_plan(
        group_by: Vec<(String, Expr)>,
        aggregates: Vec<(String, Aggregate)>,
    ) -> anyhow::Result<Vec<Stmt>> {
        Ok(vec![Stmt::from(ExprStmt {
            expr: Expr::from(OutputExpr {
                id: SinkId::from(AGGREGATED),
                kind: OutputKind::Channel,
                relation: Expr::from(AggregateExpr::new(
                    Expr::from(SourceExpr::new(SALES)),
                    group_by,
                    aggregates,
                )?),
            }),
        })])
    }

    #[test]
    fn an_aggregation_keeps_each_group_up_to_date() -> anyhow::Result<()> {
        let plan = aggregation_plan(
            vec![("shop".to_string(), var("shop"))],
            vec![
                ("n".to_string(), Aggregate::count()),
                (
                    "total".to_string(),
                    Aggregate::sum(var("price"), ScalarType::I64),
                ),
                ("low".to_string(), Aggregate::min(var("price"))),
                ("high".to_string(), Aggregate::max(var("price"))),
                (
                    "cheapest".to_string(),
                    Aggregate::extremum(
                        vec![(var("price"), Extremum::Min), (var("item"), Extremum::Min)],
                        1,
                    ),
                ),
                (
                    "priciest".to_string(),
                    Aggregate::extremum(
                        vec![(var("price"), Extremum::Max), (var("item"), Extremum::Max)],
                        1,
                    ),
                ),
            ],
        )?;
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [sales_schema()]))?;
        let source = SourceId::from(SALES);
        let sink = SinkId::from(AGGREGATED);

        // `x` and `z` tie for the cheapest item of shop `a`, and `x` is the
        // least of the two. `z` is held twice, which counts for the count and the sum.
        rt.feed(
            &source,
            [
                sale("a", "x", 3, 1),
                sale("a", "y", 5, 1),
                sale("a", "z", 3, 2),
                sale("b", "w", -4, 1),
            ],
        )?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! {
                tuple!("a", 4_u64, 14_i64, 3_i64, 5_i64, "x", "y") => 1,
                tuple!("b", 1_u64, -4_i64, -4_i64, -4_i64, "w", "w") => 1,
            }
        );

        // Retracting `x` hands the cheapest item to `z`. Shop `b` is untouched
        // and so has no change.
        rt.feed(&source, [sale("a", "x", 3, -1)])?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! {
                tuple!("a", 4_u64, 14_i64, 3_i64, 5_i64, "x", "y") => -1,
                tuple!("a", 3_u64, 11_i64, 3_i64, 5_i64, "z", "y") => 1,
            }
        );

        // A group without rows has no output row.
        rt.feed(&source, [sale("b", "w", -4, -1)])?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! {
                tuple!("b", 1_u64, -4_i64, -4_i64, -4_i64, "w", "w") => -1,
            }
        );
        Ok(())
    }

    #[test]
    fn extrema_over_one_order_yield_the_values_of_one_best_row() -> anyhow::Result<()> {
        // The least price first, and among those the greatest item. Both
        // aggregates share the order, so they describe the same row.
        let order = vec![(var("price"), Extremum::Min), (var("item"), Extremum::Max)];
        let plan = aggregation_plan(
            vec![("shop".to_string(), var("shop"))],
            vec![
                ("price".to_string(), Aggregate::extremum(order.clone(), 0)),
                ("item".to_string(), Aggregate::extremum(order, 1)),
            ],
        )?;
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [sales_schema()]))?;
        let source = SourceId::from(SALES);
        let sink = SinkId::from(AGGREGATED);

        // `x` and `z` tie on the least price, and `z` is the greater item.
        rt.feed(
            &source,
            [
                sale("a", "x", 3, 1),
                sale("a", "y", 5, 1),
                sale("a", "z", 3, 1),
            ],
        )?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! { tuple!("a", 3_i64, "z") => 1 }
        );

        // Retracting `z` leaves `x` as the best row.
        rt.feed(&source, [sale("a", "z", 3, -1)])?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! {
                tuple!("a", 3_i64, "z") => -1,
                tuple!("a", 3_i64, "x") => 1,
            }
        );
        Ok(())
    }

    #[test]
    fn a_global_aggregation_has_one_row_while_its_input_has_any() -> anyhow::Result<()> {
        let plan = aggregation_plan(
            vec![],
            vec![
                ("n".to_string(), Aggregate::count()),
                (
                    "total".to_string(),
                    Aggregate::sum(var("price"), ScalarType::I64),
                ),
            ],
        )?;
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [sales_schema()]))?;
        let source = SourceId::from(SALES);
        let sink = SinkId::from(AGGREGATED);

        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! {},
            "an empty input has no group, so not even a count of zero"
        );

        // The sum is zero, but the group has rows, so it has an output row.
        rt.feed(&source, [sale("a", "x", 2, 1), sale("b", "y", -2, 1)])?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! { tuple!(2_u64, 0_i64) => 1 }
        );

        rt.feed(&source, [sale("a", "x", 2, -1), sale("b", "y", -2, -1)])?;
        rt.commit()?;
        assert_eq!(
            rt.output(&sink)?.view().to_zset(),
            zset! { tuple!(2_u64, 0_i64) => -1 }
        );
        Ok(())
    }

    /// Sums only (a count is one), so the backend takes its linear path.
    ///
    /// Besides the price, it sums two constants of the narrower integer types,
    /// to cover how a sum widens them: `2_u32` per row to a `u64` (`2n`) and
    /// `-1_i32` per row to an `i64` (`-n`).
    fn count_and_sum_per_shop() -> Vec<(String, Aggregate)> {
        let constant = |value| Expr::from(LiteralExpr { value });
        vec![
            ("n".to_string(), Aggregate::count()),
            (
                "total".to_string(),
                Aggregate::sum(var("price"), ScalarType::I64),
            ),
            (
                "twice_n".to_string(),
                Aggregate::sum(constant(ScalarTypedValue::U32(2)), ScalarType::U64),
            ),
            (
                "minus_n".to_string(),
                Aggregate::sum(constant(ScalarTypedValue::I32(-1)), ScalarType::I64),
            ),
        ]
    }

    /// Feeds each step's rows into `sales` and collects the output's deltas.
    fn aggregated_deltas(
        plan: Vec<Stmt>,
        steps: &[Vec<ZRowInt>],
    ) -> anyhow::Result<Vec<OrdZSet<TupleValue>>> {
        let mut rt =
            Pipeline::incremental().runtime(&mut TestProgram::new(plan, [sales_schema()]))?;
        steps
            .iter()
            .map(|rows| {
                rt.feed(&SourceId::from(SALES), rows.clone())?;
                rt.commit()?;
                Ok(rt.output(&SinkId::from("aggregated"))?.view().to_zset())
            })
            .collect()
    }

    #[test]
    fn a_linear_aggregation_keeps_each_group_up_to_date() -> anyhow::Result<()> {
        let plan = aggregation_plan(
            vec![("shop".to_string(), var("shop"))],
            count_and_sum_per_shop(),
        )?;
        let deltas = aggregated_deltas(
            plan,
            &[
                // Shop `a` sums to zero but has rows, so it has an output row.
                vec![
                    sale("a", "x", 3, 1),
                    sale("a", "y", -3, 1),
                    sale("b", "z", 5, 2),
                ],
                vec![sale("a", "x", 3, -1)],
                // A group without rows has no output row.
                vec![sale("b", "z", 5, -2)],
            ],
        )?;
        assert_eq!(
            deltas,
            [
                zset! {
                    tuple!("a", 2_u64, 0_i64, 4_u64, -2_i64) => 1,
                    tuple!("b", 2_u64, 10_i64, 4_u64, -2_i64) => 1,
                },
                zset! {
                    tuple!("a", 2_u64, 0_i64, 4_u64, -2_i64) => -1,
                    tuple!("a", 1_u64, -3_i64, 2_u64, -1_i64) => 1,
                },
                zset! {
                    tuple!("b", 2_u64, 10_i64, 4_u64, -2_i64) => -1,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn the_linear_path_and_the_fold_agree_on_count_and_sum() -> anyhow::Result<()> {
        let steps = [
            vec![
                sale("a", "x", 3, 1),
                sale("a", "y", -3, 1),
                sale("b", "z", 5, 2),
            ],
            vec![sale("a", "x", 3, -1), sale("c", "w", 0, 1)],
            vec![sale("b", "z", 5, -2), sale("a", "y", -3, -1)],
            vec![sale("a", "x", 7, 3)],
            // Shops `d` and `e` are not bags. Both paths accept them alike:
            // `d` adds up like a bag of one row and `e` like an empty bag.
            vec![
                sale("d", "x", 4, 2),
                sale("d", "y", 1, -1),
                sale("e", "x", 1, 1),
                sale("e", "y", 3, 1),
                sale("e", "z", 2, -2),
            ],
        ];
        let group_by = || vec![("shop".to_string(), var("shop"))];
        let linear = aggregated_deltas(
            aggregation_plan(group_by(), count_and_sum_per_shop())?,
            &steps,
        )?;
        // A Min makes the backend fold. Its column is dropped for comparing.
        let mut with_min = count_and_sum_per_shop();
        with_min.push(("low".to_string(), Aggregate::min(var("price"))));
        let folded = aggregated_deltas(aggregation_plan(group_by(), with_min)?, &steps)?
            .into_iter()
            .map(|delta| {
                let rows = delta
                    .iter()
                    .map(|(mut row, (), weight)| {
                        row.data.pop();
                        ::dbsp::utils::Tup2(row, weight)
                    })
                    .collect();
                OrdZSet::from_keys((), rows)
            })
            .collect::<Vec<_>>();
        assert_eq!(linear, folded);
        Ok(())
    }

    #[test]
    fn an_aggregation_fails_loudly_at_runtime() -> anyhow::Result<()> {
        let fails_with = |aggregates: Vec<(String, Aggregate)>,
                          rows: Vec<ZRowInt>,
                          message: &str|
         -> anyhow::Result<()> {
            let plan = aggregation_plan(vec![], aggregates)?;
            let mut rt =
                Pipeline::incremental().runtime(&mut TestProgram::new(plan, [sales_schema()]))?;
            rt.feed(&SourceId::from(SALES), rows)?;
            let error = rt.commit().expect_err(message);
            assert!(
                error.to_string().contains(message),
                "expected '{message}', got: {error}"
            );
            Ok(())
        };
        let null_price = || ZRowInt::new(1, tuple!("a", "x", ())).expect("non-zero weight");
        let sum = (
            "total".to_string(),
            Aggregate::sum(var("price"), ScalarType::I64),
        );
        let min = ("low".to_string(), Aggregate::min(var("price")));

        let cases = [
            (
                vec![sale("a", "x", i64::MAX, 1), sale("a", "y", 1, 1)],
                "does not fit its result type i64",
            ),
            (vec![sale("a", "x", 3, -1)], "weights add up to -1"),
            (
                vec![sale("a", "x", 3, 1), sale("a", "y", 5, -1)],
                "weights add up to 0, but whose sums do not",
            ),
            (vec![null_price()], "has to be an integer"),
        ];
        for (rows, message) in cases {
            // The sum alone takes the linear path, and next to a Min the fold.
            fails_with(vec![sum.clone()], rows.clone(), message)?;
            fails_with(vec![sum.clone(), min.clone()], rows, message)?;
        }
        fails_with(
            vec![min],
            vec![null_price()],
            "An extremum's arguments must not be null",
        )?;
        Ok(())
    }

    /// Starting at node 0, repeatedly moves from a node to what `next`
    /// computes over the node's outgoing `edges`, until a node has none. `next`
    /// is computed inside the fixed point's step, so the aggregation runs in
    /// the nested circuit. Returns the nodes visited.
    fn follow_from_node_zero(
        edges: &[(u64, u64)],
        next: Aggregate,
    ) -> anyhow::Result<OrdZSet<TupleValue>> {
        let seed = ConstantExpr::set(
            table_schema("seed", [("node", ScalarType::U64)], []),
            [tuple!(0_u64)],
        )?;
        let edges = ConstantExpr::set(
            table_schema(
                "edges",
                [("from", ScalarType::U64), ("to", ScalarType::U64)],
                [],
            ),
            edges.iter().map(|(from, to)| tuple!(*from, *to)),
        )?;
        let successor = AggregateExpr::new(
            Expr::from(edges),
            vec![("from".to_string(), var("from"))],
            vec![("to".to_string(), next)],
        )?;

        let plan = vec![
            Stmt::from(VarStmt {
                name: "chain".to_string(),
                initializer: Some(self_recursion(
                    "chain",
                    node_schema("chain"),
                    Expr::from(seed),
                    Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: var("chain"),
                            alias: "cur".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: Expr::from(successor),
                            alias: "next".to_string(),
                        }),
                        on: vec![(var("node"), var("from"))],
                        attributes: Some(vec![("node".to_string(), var("next.to"))]),
                    }),
                )),
            }),
            output_stmt("chain"),
        ];

        let mut rt = Pipeline::incremental().runtime(&mut TestProgram::new(plan, []))?;
        rt.commit()?;
        Ok(rt.output(&SinkId::from("chain"))?.view().to_zset())
    }

    #[test]
    fn a_folded_aggregation_works_inside_a_fixed_point() -> anyhow::Result<()> {
        // Follow each node's least successor: 0 -> 1 -> 3.
        let visited = follow_from_node_zero(
            &[(0, 2), (0, 1), (1, 4), (1, 3), (2, 5)],
            Aggregate::min(var("to")),
        )?;
        assert_eq!(
            visited,
            zset! {
                tuple!(0_u64) => 1,
                tuple!(1_u64) => 1,
                tuple!(3_u64) => 1,
            }
        );
        Ok(())
    }

    #[test]
    fn a_linear_aggregation_works_inside_a_fixed_point() -> anyhow::Result<()> {
        // Move from each node to the node numbered like its number of
        // successors: 0 has 2, 2 has 1, 1 has 3, and 3 has none.
        let visited = follow_from_node_zero(
            &[(0, 10), (0, 11), (2, 12), (1, 13), (1, 14), (1, 15)],
            Aggregate::count(),
        )?;
        assert_eq!(
            visited,
            zset! {
                tuple!(0_u64) => 1,
                tuple!(2_u64) => 1,
                tuple!(1_u64) => 1,
                tuple!(3_u64) => 1,
            }
        );
        Ok(())
    }
}
