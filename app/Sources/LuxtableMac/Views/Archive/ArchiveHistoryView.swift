import Charts
import LuxtableCore
import LuxtableUI
import SwiftUI

/// The archive popover's history: each run's average speed over the last 30 days
/// (failed runs on the baseline, in red), and what the runs add up to.
struct ArchiveHistoryView: View {
    let history: [ArchiveDetail.Run]
    var now = Date()

    var body: some View {
        let runs = ArchiveDisplay.historyRuns(history, now: now)
        let points = ArchiveDisplay.chartPoints(history, now: now)
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            Text("History · \(ArchiveDisplay.historyPeriod())").font(DS.Font.caption).foregroundStyle(DS.textSecondary)
            if runs.isEmpty {
                Text("No archive runs in this period.").font(DS.Font.caption).foregroundStyle(DS.textTertiary)
            } else {
                if points.isEmpty {
                    Text("Nothing needed sending in this period.").font(DS.Font.caption).foregroundStyle(DS.textTertiary)
                } else {
                    chart(points)
                }
                figures(ArchiveDisplay.historyFigures(ArchiveDisplay.historySummary(history, now: now)))
            }
        }
    }

    private func chart(_ points: [ArchiveDisplay.ChartPoint]) -> some View {
        Chart(points) { p in
            PointMark(x: .value("Started", p.date), y: .value("MB/s", p.megabytesPerSecond))
                .symbol(p.failed ? .cross : .circle)
                .symbolSize(p.failed ? 48 : 24)
                .foregroundStyle(p.failed ? DS.reject : DS.accent)
                .accessibilityLabel(p.label)
        }
        .chartXScale(domain: now.addingTimeInterval(-Double(ArchiveDisplay.historyDays) * 86_400)...now)
        .chartXAxis {
            // A week apart, counted back from now: no label is cut at either edge.
            AxisMarks(values: [21, 14, 7].map { now.addingTimeInterval(-Double($0) * 86_400) }) { _ in
                AxisGridLine().foregroundStyle(DS.hairline)
                AxisValueLabel(format: .dateTime.month(.abbreviated).day()).font(DS.Font.caption)
            }
        }
        .chartYAxis {
            AxisMarks(position: .leading, values: .automatic(desiredCount: 3)) { _ in
                AxisGridLine().foregroundStyle(DS.hairline)
                AxisValueLabel().font(DS.Font.caption)
            }
        }
        .chartYAxisLabel("MB/s", position: .topLeading)
        .frame(height: 84)
        .accessibilityLabel("Archive speed per run")
    }

    private func figures(_ items: [ArchiveDisplay.HistoryFigure]) -> some View {
        Grid(alignment: .leading, horizontalSpacing: DS.Space.m, verticalSpacing: DS.Space.xs) {
            ForEach(Array(stride(from: 0, to: items.count, by: 3)), id: \.self) { row in
                GridRow {
                    ForEach(items[row..<min(row + 3, items.count)]) { f in
                        VStack(alignment: .leading, spacing: 0) {
                            Text(f.value).font(DS.Font.value.weight(.semibold)).lineLimit(1)
                            Text(f.title).font(DS.Font.caption).foregroundStyle(DS.textSecondary).lineLimit(1)
                        }
                        .accessibilityElement(children: .combine)
                    }
                }
            }
        }
    }
}
