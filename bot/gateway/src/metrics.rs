/*
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This file is part of HarTex.
 *
 * HarTex
 * Copyright (c) 2021-2027 HarTex Project Developers
 *
 * HarTex is free software; you can redistribute it and/or modify
 * it under the terms of the GNU Affero General Public License as published by
 * the Free Software Foundation; either version 3 of the License, or
 * (at your option) any later version.
 *
 * HarTex is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
 * GNU Affero General Public License for more details.
 *
 * You should have received a copy of the GNU Affero General Public License along
 * with HarTex. If not, see <https://www.gnu.org/licenses/>.
 */

use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter, UpDownCounter},
};
use twilight_model::gateway::ShardId;

#[derive(Clone)]
pub struct GatewayMetrics {
    pub events: Counter<u64>,
    pub publish_duration: Histogram<f64>,
    pub publish_errors: Counter<u64>,
    pub restarts: Counter<u64>,
    pub backoff: Histogram<f64>,
    pub spawns: Counter<u64>,
    pub heartbeat_latency: Histogram<f64>,
    pub buffered_commands: UpDownCounter<i64>,
    pub fatal_errors: Counter<u64>,
}

impl GatewayMetrics {
    pub fn new(meter: &Meter) -> Self {
        Self {
            events: meter.u64_counter("hartex.gateway.events").build(),
            publish_duration: meter
                .f64_histogram("hartex.gateway.publish.duration")
                .with_unit("s")
                .with_boundaries(vec![
                    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
                ])
                .build(),
            publish_errors: meter.u64_counter("hartex.gateway.publish.errors").build(),
            restarts: meter.u64_counter("hartex.gateway.shard.restarts").build(),
            backoff: meter
                .f64_histogram("hartex.gateway.shard.backoff")
                .with_unit("s")
                .with_boundaries(vec![1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 60.0])
                .build(),
            spawns: meter.u64_counter("hartex.gateway.shard.spawns").build(),
            heartbeat_latency: meter
                .f64_histogram("hartex.gateway.heartbeat.latency")
                .with_unit("s")
                .build(),
            buffered_commands: meter
                .i64_up_down_counter("hartex.gateway.commands.buffered")
                .build(),
            fatal_errors: meter.u64_counter("hartex.gateway.fatal_errors").build(),
        }
    }
}

pub fn shard_attr(shard: ShardId) -> KeyValue {
    KeyValue::new("shard", shard.number() as i64)
}

#[cfg(test)]
mod tests {
    use opentelemetry::{KeyValue, Value, metrics::MeterProvider as _};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
    use twilight_model::gateway::ShardId;

    use super::{GatewayMetrics, shard_attr};

    #[test]
    fn shard_attribute() {
        let attribute = shard_attr(ShardId::new(3, 10));

        assert_eq!(attribute.key.as_str(), "shard");
        assert_eq!(attribute.value, Value::I64(3));
    }

    #[test]
    fn records_events_metric() {
        let exporter = InMemoryMetricExporter::default();
        let reader = PeriodicReader::builder(exporter.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        let metrics = GatewayMetrics::new(&provider.meter("hartex.gateway.tests"));

        metrics
            .events
            .add(1, &[KeyValue::new("event_type", "READY")]);

        provider.force_flush().unwrap();
        let finished = exporter.get_finished_metrics().unwrap();
        provider.shutdown().unwrap();

        assert!(!finished.is_empty());
    }
}
