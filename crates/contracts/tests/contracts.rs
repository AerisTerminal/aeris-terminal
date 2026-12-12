use aeris_contracts::{
    InstallProviderInstrument, SeriesCadence, SeriesKey, WorkspaceChartIndicatorState,
    WorkspaceChartSettingsTemplateState, WorkspaceChartState, WorkspaceChartStudyState,
    WorkspaceDrawingTemplateState, WorkspaceDrawingToolDefaultState,
    WorkspaceIndicatorTemplateState, WorkspaceInstrumentDrawingsState, WorkspaceLayoutState,
    WorkspaceMarketRecordingState, WorkspaceOrderBookState, WorkspaceOrderFlowSettingsState,
    WorkspacePaneKind, WorkspacePaneState, WorkspaceRecordedInstrumentState,
    WorkspaceSavedLayoutState, WorkspaceScanComparison, WorkspaceScanConditionState,
    WorkspaceScanMatchMode, WorkspaceScanOperandKind, WorkspaceScanOperandState,
    WorkspaceScanStudyParameterState, WorkspaceScreenerScanState, WorkspaceSplitAxis,
    WorkspaceState, WorkspaceStudyDependencyKind, WorkspaceStudyDependencyState,
    WorkspaceStudyMarketStream, WorkspaceStudySettingState, WorkspaceTabState,
    WorkspaceWatchlistEntryState, workspace_study_setting_state,
};
use prost::Message as _;

#[test]
fn provider_variable_price_grid_round_trips_and_old_terms_remain_unknown() {
    let instrument = InstallProviderInstrument {
        contract_metadata: Some(Box::new(aeris_contracts::ProviderContractMetadata {
            price_significant_figures: Some(5),
            price_max_decimals: Some(1),
            instrument_class: Some(
                aeris_contracts::ProviderInstrumentClass::CryptoPerpetual as i32,
            ),
            ..Default::default()
        })),
        ..Default::default()
    };
    let decoded = InstallProviderInstrument::decode(instrument.encode_to_vec().as_slice())
        .expect("instrument with variable price grid decodes");
    assert_eq!(decoded, instrument);
    let legacy = aeris_contracts::ProviderContractMetadata::decode(
        aeris_contracts::ProviderContractMetadata {
            currency: Some("USD".into()),
            ..Default::default()
        }
        .encode_to_vec()
        .as_slice(),
    )
    .expect("legacy contract metadata decodes");
    assert_eq!(legacy.price_significant_figures, None);
    assert_eq!(legacy.price_max_decimals, None);
    assert_eq!(legacy.instrument_class, None);
}

fn sample_instrument() -> InstallProviderInstrument {
    InstallProviderInstrument {
        provider: "rithmic".into(),
        session_generation: 2,
        selection_generation: 3,
        instrument_id: "instrument:rithmic:CME:MNQU6".into(),
        provider_symbol: "MNQU6".into(),
        display_symbol: "MNQ".into(),
        venue_id: "CME".into(),
        price_scale: 2,
        quantity_scale: 0,
        entitlement_id: "rithmic-test:CME-Delayed:MNQU6".into(),
        price_increment: Some(25),
        ..Default::default()
    }
}

fn sample_chart_state() -> WorkspaceChartState {
    WorkspaceChartState {
        studies: vec![WorkspaceChartStudyState {
            local_id: 1,
            identifier: "builtin.sma".into(),
            implementation_revision: 1,
            settings: vec![WorkspaceStudySettingState {
                identifier: "period".into(),
                value: Some(workspace_study_setting_state::Value::Integer(20)),
            }],
            dependencies: vec![WorkspaceStudyDependencyState {
                kind: WorkspaceStudyDependencyKind::CurrentChartSeries as i32,
                streams: vec![WorkspaceStudyMarketStream::Bars as i32],
                ..WorkspaceStudyDependencyState::default()
            }],
            visible: true,
            output_identifiers: vec!["sma".into()],
            line_width: 3,
            output_colors: vec!["#2962ff".into()],
        }],
        ..WorkspaceChartState::default()
    }
}

fn workspace_tab() -> WorkspaceTabState {
    let instrument = sample_instrument();
    let series = SeriesKey {
        provider: "rithmic".into(),
        instrument_id: instrument.instrument_id.clone(),
        cadence_value: 60,
        definition_revision: 1,
        entitlement_id: instrument.entitlement_id.clone(),
        cadence: SeriesCadence::FixedSeconds as i32,
    };
    WorkspaceTabState {
        workspace_id: 5,
        label: "Futures".into(),
        split_axis: WorkspaceSplitAxis::Vertical as i32,
        panes: vec![WorkspacePaneState {
            pane_id: 7,
            consumer_id: 11,
            kind: WorkspacePaneKind::Chart as i32,
            instrument: Some(instrument),
            series: Some(series),
            viewport_start_unix_nanos: Some(1),
            viewport_end_unix_nanos: Some(2),
            size_basis_points: 10_000,
            generation: 4,
            side_panel_visibility: 3,
            side_panel_width: 420,
            side_panel_split_basis_points: 5_000,
            interval: "1m".into(),
            order_book: Some(WorkspaceOrderBookState {
                chosen_columns: 0b11_0011_1110,
                imbalance_ratio: 4,
                large_lot_quantity: 50,
            }),
            chart: Some(sample_chart_state()),
        }],
        active_pane_id: 7,
        generation: 6,
        layout: Some(WorkspaceLayoutState {
            pane_id: 7,
            ..WorkspaceLayoutState::default()
        }),
        saved_layout_id: 0,
        chart_sync: Some(0b0110),
    }
}

#[test]
fn retired_process_lifecycle_workspace_fields_are_ignored_when_loading_old_bytes() {
    #[derive(Clone, PartialEq, prost::Message)]
    struct LegacyWarmWorkspaceFields {
        #[prost(string, tag = "1")]
        provider: String,
        #[prost(bool, tag = "6")]
        warm_mode_enabled: bool,
        #[prost(int32, tag = "7")]
        resource_mode: i32,
        #[prost(uint32, tag = "8")]
        schema_revision: u32,
        #[prost(uint32, tag = "9")]
        cache_manifest_revision: u32,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    struct LegacyAutostartWorkspaceFields {
        #[prost(int32, tag = "11")]
        lifetime_mode: i32,
        #[prost(bool, tag = "12")]
        autostart_enabled: bool,
        #[prost(bool, tag = "13")]
        markets_live_permitted: bool,
    }

    let warm = LegacyWarmWorkspaceFields {
        provider: "rithmic".into(),
        warm_mode_enabled: true,
        resource_mode: 4,
        schema_revision: 7,
        cache_manifest_revision: 9,
    };
    let autostart = LegacyAutostartWorkspaceFields {
        lifetime_mode: 2,
        autostart_enabled: true,
        markets_live_permitted: true,
    };
    let mut encoded = warm.encode_to_vec();
    encoded.extend(autostart.encode_to_vec());
    let decoded =
        WorkspaceState::decode(encoded.as_slice()).expect("retired tags decode as unknown fields");
    assert_eq!(decoded.provider, "rithmic");
    assert_eq!(decoded.schema_revision, 7);
}

#[test]
fn chart_settings_templates_saved_with_a_chart_type_load_their_styling_only() {
    #[derive(Clone, PartialEq, prost::Message)]
    struct LegacyChartSettingsTemplateState {
        #[prost(string, tag = "1")]
        name: String,
        #[prost(string, tag = "2")]
        chart_type: String,
        #[prost(uint32, tag = "4")]
        crosshair_mode: u32,
        #[prost(string, tag = "5")]
        time_zone: String,
    }

    let legacy = LegacyChartSettingsTemplateState {
        name: "Scalping".into(),
        chart_type: "footprint".into(),
        crosshair_mode: 2,
        time_zone: "Europe/London".into(),
    };
    let decoded = WorkspaceChartSettingsTemplateState::decode(legacy.encode_to_vec().as_slice())
        .expect("the retired chart type decodes as an unknown field");
    assert_eq!(decoded.name, "Scalping");
    assert_eq!(decoded.crosshair_mode, 2);
    assert_eq!(decoded.time_zone, "Europe/London");
}

fn sample_screener_scan() -> WorkspaceScreenerScanState {
    WorkspaceScreenerScanState {
        name: "Oversold".into(),
        interval: "1D".into(),
        match_mode: WorkspaceScanMatchMode::All as i32,
        universe_limit: 100,
        conditions: vec![WorkspaceScanConditionState {
            left: Some(WorkspaceScanOperandState {
                kind: WorkspaceScanOperandKind::Study as i32,
                study: "macd".into(),
                study_parameters: vec![
                    WorkspaceScanStudyParameterState {
                        name: "fast".into(),
                        units: 12,
                        scale: 0,
                    },
                    WorkspaceScanStudyParameterState {
                        name: "slow".into(),
                        units: 26,
                        scale: 0,
                    },
                ],
                study_output: "signal".into(),
                ..WorkspaceScanOperandState::default()
            }),
            comparison: WorkspaceScanComparison::Between as i32,
            right: Some(WorkspaceScanOperandState {
                kind: WorkspaceScanOperandKind::Number as i32,
                number_units: -125,
                number_scale: 2,
                ..WorkspaceScanOperandState::default()
            }),
            upper: Some(WorkspaceScanOperandState {
                kind: WorkspaceScanOperandKind::Study as i32,
                study: "bollinger".into(),
                study_parameters: vec![WorkspaceScanStudyParameterState {
                    name: "deviation".into(),
                    units: 25,
                    scale: 1,
                }],
                study_output: "upper".into(),
                ..WorkspaceScanOperandState::default()
            }),
        }],
    }
}

fn sample_indicator_template() -> WorkspaceIndicatorTemplateState {
    WorkspaceIndicatorTemplateState {
        name: "Scalping".into(),
        indicators: vec![WorkspaceChartIndicatorState {
            kind: "volume".into(),
            visible: true,
            volume: None,
            session_profile: None,
        }],
        studies: vec![WorkspaceChartStudyState {
            local_id: 1,
            identifier: "builtin.sma".into(),
            visible: true,
            ..WorkspaceChartStudyState::default()
        }],
        order_flow: Some(WorkspaceOrderFlowSettingsState {
            show_cumulative_delta: true,
            ..WorkspaceOrderFlowSettingsState::default()
        }),
        favorite: true,
    }
}

#[test]
fn workspace_contract_round_trips_directly_as_protobuf() {
    let tab = workspace_tab();
    let watchlist_instrument = tab.panes[0].instrument.clone();
    let workspace = WorkspaceState {
        provider: "rithmic".into(),
        market: "MNQ".into(),
        interval_seconds: 60,
        watchlist: vec!["MNQ".into(), "ES".into()],
        workspace_revision: 3,
        schema_revision: 1,
        layout_generation: 9,
        active_workspace_id: tab.workspace_id,
        workspace_tabs: vec![tab],
        chart_settings_templates: Vec::new(),
        default_chart_settings: None,
        watchlist_entries: vec![WorkspaceWatchlistEntryState {
            instrument: watchlist_instrument,
            flag_color: "#335CFF".into(),
        }],
        drawing_templates: vec![WorkspaceDrawingTemplateState {
            kind: "trend_line".into(),
            name: "Orange".into(),
            template_json: r#"{"name":"Orange","kind":"trend_line","options":{}}"#.into(),
        }],
        saved_layouts: Vec::new(),
        chart_chrome: None,
        screener_scans: vec![sample_screener_scan()],
        indicator_templates: vec![sample_indicator_template()],
        market_recording: None,
        drawing_tool_defaults: vec![WorkspaceDrawingToolDefaultState {
            kind: "trend_line".into(),
            options_json: r#"{"width":1.0}"#.into(),
        }],
    };
    let decoded =
        WorkspaceState::decode(workspace.encode_to_vec().as_slice()).expect("workspace decodes");
    assert_eq!(decoded, workspace);
}

#[test]
fn market_recording_round_trips_and_older_workspaces_keep_their_bytes() {
    let mut workspace = WorkspaceState {
        workspace_revision: 3,
        workspace_tabs: vec![workspace_tab()],
        ..WorkspaceState::default()
    };
    let bytes = workspace.encode_to_vec();
    let decoded = WorkspaceState::decode(bytes.as_slice()).expect("legacy workspace decodes");
    assert_eq!(decoded.market_recording, None);
    assert_eq!(decoded.encode_to_vec(), bytes);

    workspace.market_recording = Some(WorkspaceMarketRecordingState {
        instruments: vec![WorkspaceRecordedInstrumentState {
            provider: "provider-a".into(),
            instrument_id: "instrument-1".into(),
            display_symbol: "ABC".into(),
        }],
        capacity_bytes: 2 * 1024 * 1024 * 1024,
    });
    let decoded =
        WorkspaceState::decode(workspace.encode_to_vec().as_slice()).expect("workspace decodes");
    assert_eq!(decoded, workspace);
}

fn sample_semantic_study_settings() -> Vec<WorkspaceStudySettingState> {
    use aeris_contracts::{
        WorkspaceStudyDecimalState, WorkspaceStudySessionState, WorkspaceStudySourceState,
        WorkspaceStudySymbolState, WorkspaceStudyTimeframeState,
    };

    vec![
        WorkspaceStudySettingState {
            identifier: "bull_color".into(),
            value: Some(workspace_study_setting_state::Value::Color(0x22c5_5eff)),
        },
        WorkspaceStudySettingState {
            identifier: "rs_symbol".into(),
            value: Some(workspace_study_setting_state::Value::Symbol(
                WorkspaceStudySymbolState {
                    provider_id: "rithmic".into(),
                    instrument_id: "ES".into(),
                },
            )),
        },
        WorkspaceStudySettingState {
            identifier: "adr_tf".into(),
            value: Some(workspace_study_setting_state::Value::Timeframe(
                WorkspaceStudyTimeframeState {
                    interval: "1D".into(),
                },
            )),
        },
        WorkspaceStudySettingState {
            identifier: "rth".into(),
            value: Some(workspace_study_setting_state::Value::Session(
                WorkspaceStudySessionState {
                    start_minute: 570,
                    end_minute: 960,
                    time_zone: "America/New_York".into(),
                },
            )),
        },
        WorkspaceStudySettingState {
            identifier: "anchor".into(),
            value: Some(workspace_study_setting_state::Value::Timestamp(
                1_700_000_000_000_000_000,
            )),
        },
        WorkspaceStudySettingState {
            identifier: "level".into(),
            value: Some(workspace_study_setting_state::Value::Price(
                WorkspaceStudyDecimalState {
                    mantissa: 500_025,
                    scale: 2,
                },
            )),
        },
        WorkspaceStudySettingState {
            identifier: "src".into(),
            value: Some(workspace_study_setting_state::Value::Source(
                WorkspaceStudySourceState {
                    kind: 9,
                    study_local_id: 2,
                    output_identifier: "ema".into(),
                },
            )),
        },
    ]
}

#[test]
fn semantic_study_settings_round_trip_and_older_studies_keep_their_bytes() {
    let study = WorkspaceChartStudyState {
        local_id: 7,
        identifier: "corpus.ksr6".into(),
        implementation_revision: 1,
        visible: true,
        output_identifiers: vec!["ma_10".into()],
        settings: sample_semantic_study_settings(),
        ..WorkspaceChartStudyState::default()
    };

    let decoded = WorkspaceChartStudyState::decode(study.encode_to_vec().as_slice())
        .expect("semantic study settings decode");
    assert_eq!(decoded, study);
}

#[test]
fn panes_written_before_order_book_settings_open_with_none_and_keep_their_bytes() {
    let mut pane = workspace_tab().panes.remove(0);
    pane.order_book = None;
    let bytes = pane.encode_to_vec();
    let decoded = WorkspacePaneState::decode(bytes.as_slice()).expect("legacy pane decodes");
    assert_eq!(decoded.order_book, None);
    assert_eq!(decoded.encode_to_vec(), bytes);
}

#[test]
fn workspaces_written_before_saved_scans_open_with_none() {
    #[derive(Clone, PartialEq, prost::Message)]
    struct WorkspaceStateBeforeScans {
        #[prost(string, tag = "1")]
        provider: String,
        #[prost(uint32, tag = "8")]
        schema_revision: u32,
        #[prost(message, repeated, tag = "16")]
        workspace_tabs: Vec<WorkspaceTabState>,
    }

    let before = WorkspaceStateBeforeScans {
        provider: "rithmic".into(),
        schema_revision: 6,
        workspace_tabs: vec![workspace_tab()],
    };
    let decoded = WorkspaceState::decode(before.encode_to_vec().as_slice())
        .expect("a document without tag 23 decodes");
    assert_eq!(decoded.screener_scans, Vec::new());
    assert_eq!(decoded.workspace_tabs, before.workspace_tabs);
}

#[test]
fn a_scan_with_the_retired_timeframe_tag_decodes_without_an_interval() {
    #[derive(Clone, PartialEq, prost::Message)]
    struct RetiredScan {
        #[prost(string, tag = "1")]
        name: String,
        #[prost(int32, tag = "2")]
        timeframe: i32,
        #[prost(uint32, tag = "4")]
        universe_limit: u32,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    struct RetiredWorkspace {
        #[prost(message, repeated, tag = "23")]
        screener_scans: Vec<RetiredScan>,
    }

    let retired = RetiredWorkspace {
        screener_scans: vec![RetiredScan {
            name: "Daily".into(),
            timeframe: 4,
            universe_limit: 100,
        }],
    };
    let decoded = WorkspaceState::decode(retired.encode_to_vec().as_slice())
        .expect("the retired tag is skipped, not a decode failure");
    assert_eq!(decoded.screener_scans.len(), 1);
    assert_eq!(decoded.screener_scans[0].name, "Daily");
    assert_eq!(decoded.screener_scans[0].interval, "");
}

#[test]
fn saved_layouts_round_trip_with_the_tab_that_shows_them() {
    let mut tab = workspace_tab();
    tab.saved_layout_id = 3;
    let workspace = WorkspaceState {
        active_workspace_id: tab.workspace_id,
        workspace_tabs: vec![tab.clone()],
        saved_layouts: vec![WorkspaceSavedLayoutState {
            layout_id: 3,
            name: "Futures".into(),
            autosave: false,
            saved_at_unix_ms: 1_700_000_000_000,
            last_opened_unix_ms: 1_700_000_100_000,
            tab: Some(tab),
            instrument_drawings: vec![WorkspaceInstrumentDrawingsState {
                provider: "rithmic".into(),
                instrument_id: "instrument:rithmic:CME:MNQU6".into(),
                chart_state_json: r#"{"schema":"aeris_charts-drawings"}"#.into(),
                locked_drawing_ids: Vec::new(),
                pane_id: 1,
            }],
        }],
        ..WorkspaceState::default()
    };
    let decoded =
        WorkspaceState::decode(workspace.encode_to_vec().as_slice()).expect("workspace decodes");
    assert_eq!(decoded, workspace);
    assert_eq!(decoded.workspace_tabs[0].saved_layout_id, 3);
}

#[test]
fn every_series_cadence_round_trips_with_entitlement_identity() {
    for (cadence, value) in [
        (SeriesCadence::FixedSeconds, 180),
        (SeriesCadence::Trades, 100),
        (SeriesCadence::SessionDays, 3),
        (SeriesCadence::CalendarWeeks, 1),
        (SeriesCadence::CalendarMonths, 1),
    ] {
        let series = SeriesKey {
            provider: "rithmic".into(),
            instrument_id: "instrument:rithmic:CME:MNQU6".into(),
            cadence_value: value,
            definition_revision: 1,
            entitlement_id: "rithmic-test:CME-Delayed:MNQU6".into(),
            cadence: cadence as i32,
        };
        let decoded = SeriesKey::decode(series.encode_to_vec().as_slice()).expect("series decodes");
        assert_eq!(decoded, series);
    }
}
