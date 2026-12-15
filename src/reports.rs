//! Standard reports (server and database) and the Query Store reports.
//! A report is a list of sections; each runs one query and shows a bar chart
//! and/or a grid. Query Store rows can show, force and unforce plans.

use eframe::egui::{self, Color32, RichText};

use crate::db::{lit, quote, ResultSet};
use crate::grid;
use crate::plan::Plan;
use crate::task::{bar_chart, Cx, Done, Page};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    ServerDashboard,
    TopCpu,
    TopIo,
    Memory,
    Waits,
    SchemaChanges,
    Sessions,
    DiskUsage,
    TopTables,
    IndexUsage,
    IndexPhysical,
    MissingIndexes,
    Backups,
    QsTop,
    QsRegressed,
    QsOverall,
    QsForced,
    QsVariation,
    QsWaits,
}

pub const SERVER_REPORTS: &[(Kind, &str)] = &[
    (Kind::ServerDashboard, "Server Dashboard"),
    (Kind::TopCpu, "Performance – Top Queries by Total CPU Time"),
    (Kind::TopIo, "Performance – Top Queries by Total IO"),
    (Kind::Waits, "Performance – Wait Statistics"),
    (Kind::Memory, "Memory Consumption"),
    (Kind::Sessions, "Activity – All Sessions"),
    (Kind::SchemaChanges, "Schema Changes History"),
];

pub const DATABASE_REPORTS: &[(Kind, &str)] = &[
    (Kind::DiskUsage, "Disk Usage"),
    (Kind::TopTables, "Disk Usage by Top Tables"),
    (Kind::IndexUsage, "Index Usage Statistics"),
    (Kind::IndexPhysical, "Index Physical Statistics"),
    (Kind::MissingIndexes, "Missing Indexes"),
    (Kind::Backups, "Backup and Restore Events"),
];

pub const QUERY_STORE_REPORTS: &[(Kind, &str)] = &[
    (Kind::QsRegressed, "Regressed Queries"),
    (Kind::QsOverall, "Overall Resource Consumption"),
    (Kind::QsTop, "Top Resource Consuming Queries"),
    (Kind::QsForced, "Queries With Forced Plans"),
    (Kind::QsVariation, "Queries With High Variation"),
    (Kind::QsWaits, "Query Wait Statistics"),
];

pub fn report_name(kind: Kind) -> &'static str {
    SERVER_REPORTS.iter().chain(DATABASE_REPORTS).chain(QUERY_STORE_REPORTS).find(|(k, _)| *k == kind).map(|(_, n)| *n).unwrap_or("Report")
}

pub fn kind_from_key(key: &str) -> Option<Kind> {
    SERVER_REPORTS.iter().chain(DATABASE_REPORTS).chain(QUERY_STORE_REPORTS).find(|(k, _)| format!("{k:?}") == key).map(|(k, _)| *k)
}

struct Section {
    title: &'static str,
    sql: String,
    /// label column, value column, unit
    chart: Option<(usize, usize, &'static str)>,
    set: Option<ResultSet>,
    error: Option<String>,
    sel: Option<(usize, usize)>,
}

fn sec(title: &'static str, sql: String, chart: Option<(usize, usize, &'static str)>) -> Section {
    Section { title, sql, chart, set: None, error: None, sel: None }
}

const METRICS: &[(&str, &str)] = &[
    ("[Total Duration (ms)]", "Duration"),
    ("[Total CPU (ms)]", "CPU time"),
    ("[Total Logical Reads]", "Logical reads"),
    ("[Executions]", "Execution count"),
];

pub struct Report {
    pub kind: Kind,
    pub db: Option<String>,
    sections: Vec<Section>,
    hours: u32,
    metric: usize,
    loaded_at: Option<chrono::DateTime<chrono::Local>>,
    plan: Option<Plan>,
    plan_title: String,
    show_plan: bool,
    status: String,
}

impl Report {
    pub fn new(kind: Kind, db: Option<&str>) -> Self {
        let mut r = Report { kind, db: db.map(str::to_string), sections: Vec::new(), hours: 24, metric: 0, loaded_at: None, plan: None, plan_title: String::new(), show_plan: false, status: String::new() };
        r.build();
        r
    }

    fn is_qs(&self) -> bool {
        matches!(self.kind, Kind::QsTop | Kind::QsRegressed | Kind::QsOverall | Kind::QsForced | Kind::QsVariation | Kind::QsWaits)
    }

    fn build(&mut self) {
        let h = self.hours;
        let db = self.db.clone().unwrap_or_default();
        let u = if db.is_empty() { String::new() } else { format!("USE {};\n", quote(&db)) };
        let window = format!("i.start_time >= DATEADD(HOUR, -{h}, SYSUTCDATETIME())");
        let qs_from = "FROM sys.query_store_runtime_stats rs \
             JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id \
             JOIN sys.query_store_plan p ON p.plan_id = rs.plan_id \
             JOIN sys.query_store_query q ON q.query_id = p.query_id \
             JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id";
        self.sections = match self.kind {
            Kind::ServerDashboard => vec![
                sec("Configuration", "SELECT CAST(SERVERPROPERTY('ServerName') AS nvarchar(256)) AS [Server], CAST(SERVERPROPERTY('Edition') AS nvarchar(256)) AS [Edition], CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(64)) AS [Version], (SELECT sqlserver_start_time FROM sys.dm_os_sys_info) AS [Started], (SELECT cpu_count FROM sys.dm_os_sys_info) AS [CPUs], (SELECT COUNT(*) FROM sys.databases) AS [Databases], (SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE is_user_process = 1) AS [User Sessions]".into(), None),
                sec("CPU time by database (since restart)", "SELECT TOP (15) ISNULL(DB_NAME(CAST(pa.value AS int)), N'(resource / ad hoc)') AS [Database], SUM(qs.total_worker_time) / 1000 AS [CPU (ms)] FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_plan_attributes(qs.plan_handle) pa WHERE pa.attribute = N'dbid' GROUP BY pa.value ORDER BY 2 DESC".into(), Some((0, 1, "ms"))),
                sec("Logical reads by database (since restart)", "SELECT TOP (15) ISNULL(DB_NAME(CAST(pa.value AS int)), N'(resource / ad hoc)') AS [Database], SUM(qs.total_logical_reads) AS [Logical Reads] FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_plan_attributes(qs.plan_handle) pa WHERE pa.attribute = N'dbid' GROUP BY pa.value ORDER BY 2 DESC".into(), Some((0, 1, "reads"))),
                sec("Database sizes", "SELECT DB_NAME(database_id) AS [Database], CAST(SUM(CAST(size AS bigint)) * 8 / 1024.0 AS decimal(18,1)) AS [Size (MB)] FROM sys.master_files GROUP BY database_id ORDER BY 2 DESC".into(), Some((0, 1, "MB"))),
            ],
            Kind::TopCpu | Kind::TopIo => {
                let (order, label) = if self.kind == Kind::TopCpu { ("qs.total_worker_time", 2) } else { ("qs.total_logical_reads + qs.total_logical_writes", 4) };
                vec![sec(
                    "Top 20 queries since their plans were cached",
                    format!(
                        "SELECT TOP (20) LEFT(REPLACE(REPLACE(SUBSTRING(t.text, qs.statement_start_offset / 2 + 1, (CASE qs.statement_end_offset WHEN -1 THEN DATALENGTH(t.text) ELSE qs.statement_end_offset END - qs.statement_start_offset) / 2 + 1), CHAR(13), N' '), CHAR(10), N' '), 4000) AS [Query], \
                         DB_NAME(t.dbid) AS [Database], qs.total_worker_time / 1000 AS [Total CPU (ms)], qs.total_worker_time / 1000 / qs.execution_count AS [Avg CPU (ms)], \
                         qs.total_logical_reads + qs.total_logical_writes AS [Total IO], qs.execution_count AS [Executions], qs.last_execution_time AS [Last Run] \
                         FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) t ORDER BY {order} DESC"
                    ),
                    Some((0, label, if label == 2 { "ms" } else { "" })),
                )]
            }
            Kind::Waits => vec![sec(
                "Top waits since restart (idle waits excluded)",
                "SELECT TOP (20) wait_type AS [Wait Type], wait_time_ms / 1000 AS [Wait (s)], waiting_tasks_count AS [Waits], CAST(wait_time_ms * 1.0 / NULLIF(waiting_tasks_count, 0) AS decimal(18,1)) AS [Avg (ms)] FROM sys.dm_os_wait_stats WHERE wait_time_ms > 0 AND wait_type NOT LIKE N'%SLEEP%' AND wait_type NOT LIKE N'%IDLE%' AND wait_type NOT LIKE N'%QUEUE%' AND wait_type NOT LIKE N'XE%' AND wait_type NOT LIKE N'BROKER%' AND wait_type NOT LIKE N'HADR%' AND wait_type NOT LIKE N'SQLTRACE%' AND wait_type NOT IN (N'CHECKPOINT_QUEUE', N'DIRTY_PAGE_POLL', N'WAITFOR', N'REQUEST_FOR_DEADLOCK_SEARCH', N'LOGMGR_QUEUE', N'SP_SERVER_DIAGNOSTICS_SLEEP', N'QDS_PERSIST_TASK_MAIN_LOOP_SLEEP', N'QDS_ASYNC_QUEUE', N'PWAIT_EXTENSIBILITY_CLEANUP_TASK') ORDER BY wait_time_ms DESC".into(),
                Some((0, 1, "s")),
            )],
            Kind::Memory => vec![
                sec("Memory by component", "SELECT TOP (15) type AS [Component], CAST(SUM(pages_kb) / 1024.0 AS decimal(18,1)) AS [MB] FROM sys.dm_os_memory_clerks GROUP BY type ORDER BY SUM(pages_kb) DESC".into(), Some((0, 1, "MB"))),
                sec("Buffer pool by database", "SELECT ISNULL(DB_NAME(database_id), N'(resource)') AS [Database], CAST(COUNT_BIG(*) * 8 / 1024.0 AS decimal(18,1)) AS [Cached MB] FROM sys.dm_os_buffer_descriptors GROUP BY database_id ORDER BY COUNT_BIG(*) DESC".into(), Some((0, 1, "MB"))),
            ],
            Kind::Sessions => vec![
                sec("Sessions by login", "SELECT login_name AS [Login], COUNT(*) AS [Sessions], SUM(CASE WHEN status = N'running' THEN 1 ELSE 0 END) AS [Running], SUM(cpu_time) AS [CPU (ms)], SUM(reads) AS [Reads] FROM sys.dm_exec_sessions WHERE is_user_process = 1 GROUP BY login_name ORDER BY 2 DESC".into(), Some((0, 1, "sessions"))),
                sec("Sessions by application", "SELECT ISNULL(NULLIF(program_name, N''), N'(none)') AS [Application], COUNT(*) AS [Sessions] FROM sys.dm_exec_sessions WHERE is_user_process = 1 GROUP BY program_name ORDER BY 2 DESC".into(), Some((0, 1, "sessions"))),
            ],
            Kind::SchemaChanges => vec![sec(
                "Objects created, changed or dropped (default trace)",
                "DECLARE @p nvarchar(260) = (SELECT path FROM sys.traces WHERE is_default = 1);\nIF @p IS NULL BEGIN RAISERROR(N'The default trace is turned off on this server.', 16, 1); RETURN; END\n\
                 SELECT TOP (500) t.StartTime AS [Time], t.DatabaseName AS [Database], t.ObjectName AS [Object], e.name AS [Event], t.LoginName AS [Login], t.ApplicationName AS [Application] \
                 FROM sys.fn_trace_gettable(@p, DEFAULT) t JOIN sys.trace_events e ON e.trace_event_id = t.EventClass \
                 WHERE t.EventClass IN (46, 47, 164) AND t.DatabaseName <> N'tempdb' AND t.ObjectType <> 21587 ORDER BY t.StartTime DESC"
                    .into(),
                None,
            )],
            Kind::DiskUsage => vec![
                sec("Space", format!("{u}SELECT CAST(SUM(CASE WHEN type = 0 THEN CAST(size AS bigint) END) * 8 / 1024.0 AS decimal(18,1)) AS [Data Files (MB)], CAST(SUM(CASE WHEN type = 0 THEN CAST(FILEPROPERTY(name, 'SpaceUsed') AS bigint) END) * 8 / 1024.0 AS decimal(18,1)) AS [Data Used (MB)], CAST(SUM(CASE WHEN type = 1 THEN CAST(size AS bigint) END) * 8 / 1024.0 AS decimal(18,1)) AS [Log Files (MB)], CAST(SUM(CASE WHEN type = 1 THEN CAST(FILEPROPERTY(name, 'SpaceUsed') AS bigint) END) * 8 / 1024.0 AS decimal(18,1)) AS [Log Used (MB)] FROM sys.database_files"), None),
                sec("Files", format!("{u}SELECT name AS [File], type_desc AS [Type], CAST(CAST(size AS bigint) * 8 / 1024.0 AS decimal(18,1)) AS [Size (MB)], CAST(CAST(FILEPROPERTY(name, 'SpaceUsed') AS bigint) * 8 / 1024.0 AS decimal(18,1)) AS [Used (MB)], physical_name AS [Path] FROM sys.database_files ORDER BY file_id"), Some((0, 2, "MB"))),
                sec("Largest tables", format!("{u}SELECT TOP (15) s.name + N'.' + t.name AS [Table], CAST(SUM(a.total_pages) * 8 / 1024.0 AS decimal(18,2)) AS [Reserved (MB)] FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id JOIN sys.partitions p ON p.object_id = t.object_id JOIN sys.allocation_units a ON a.container_id = p.partition_id GROUP BY s.name, t.name ORDER BY SUM(a.total_pages) DESC"), Some((0, 1, "MB"))),
            ],
            Kind::TopTables => vec![sec(
                "Top 100 tables by reserved space",
                format!(
                    "{u}SELECT TOP (100) s.name + N'.' + t.name AS [Table], SUM(CASE WHEN p.index_id IN (0, 1) THEN p.rows ELSE 0 END) AS [Rows], \
                     CAST(SUM(a.total_pages) * 8 / 1024.0 AS decimal(18,2)) AS [Reserved (MB)], CAST(SUM(CASE WHEN p.index_id IN (0, 1) THEN a.data_pages ELSE 0 END) * 8 / 1024.0 AS decimal(18,2)) AS [Data (MB)], \
                     CAST((SUM(a.used_pages) - SUM(CASE WHEN p.index_id IN (0, 1) THEN a.data_pages ELSE 0 END)) * 8 / 1024.0 AS decimal(18,2)) AS [Indexes (MB)], \
                     CAST((SUM(a.total_pages) - SUM(a.used_pages)) * 8 / 1024.0 AS decimal(18,2)) AS [Unused (MB)] \
                     FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id JOIN sys.partitions p ON p.object_id = t.object_id JOIN sys.allocation_units a ON a.container_id = p.partition_id \
                     GROUP BY s.name, t.name ORDER BY SUM(a.total_pages) DESC"
                ),
                Some((0, 2, "MB")),
            )],
            Kind::IndexUsage => vec![sec(
                "How indexes are read and written (since restart)",
                format!(
                    "{u}SELECT TOP (200) OBJECT_SCHEMA_NAME(i.object_id) + N'.' + OBJECT_NAME(i.object_id) + N' / ' + ISNULL(i.name, N'(heap)') AS [Index], i.type_desc AS [Type], \
                     ISNULL(us.user_seeks, 0) + ISNULL(us.user_scans, 0) + ISNULL(us.user_lookups, 0) AS [Reads], ISNULL(us.user_seeks, 0) AS [Seeks], ISNULL(us.user_scans, 0) AS [Scans], \
                     ISNULL(us.user_lookups, 0) AS [Lookups], ISNULL(us.user_updates, 0) AS [Updates], us.last_user_seek AS [Last Seek], us.last_user_scan AS [Last Scan] \
                     FROM sys.indexes i JOIN sys.objects o ON o.object_id = i.object_id LEFT JOIN sys.dm_db_index_usage_stats us ON us.database_id = DB_ID() AND us.object_id = i.object_id AND us.index_id = i.index_id \
                     WHERE o.is_ms_shipped = 0 AND o.type = 'U' ORDER BY 3 DESC"
                ),
                Some((0, 2, "reads")),
            )],
            Kind::IndexPhysical => vec![sec(
                "Fragmented indexes (over 5%, at least 100 pages)",
                format!(
                    "{u}SELECT TOP (200) OBJECT_SCHEMA_NAME(ps.object_id) + N'.' + OBJECT_NAME(ps.object_id) + N' / ' + ISNULL(i.name, N'(heap)') AS [Index], i.type_desc AS [Type], \
                     CAST(ps.avg_fragmentation_in_percent AS decimal(5,1)) AS [Fragmentation %], ps.page_count AS [Pages], \
                     CASE WHEN ps.avg_fragmentation_in_percent >= 30 THEN N'Rebuild' ELSE N'Reorganize' END AS [Recommendation] \
                     FROM sys.dm_db_index_physical_stats(DB_ID(), NULL, NULL, NULL, 'LIMITED') ps JOIN sys.indexes i ON i.object_id = ps.object_id AND i.index_id = ps.index_id \
                     WHERE ps.avg_fragmentation_in_percent > 5 AND ps.page_count >= 100 AND ps.index_id > 0 ORDER BY ps.avg_fragmentation_in_percent DESC"
                ),
                Some((0, 2, "%")),
            )],
            Kind::MissingIndexes => vec![sec(
                "Indexes the optimizer asked for (since restart)",
                format!(
                    "{u}SELECT TOP (50) d.statement AS [Table], CAST(s.avg_user_impact AS decimal(5,1)) AS [Impact %], s.user_seeks + s.user_scans AS [Uses], \
                     CAST(s.avg_total_user_cost * s.avg_user_impact * (s.user_seeks + s.user_scans) / 100.0 AS decimal(18,1)) AS [Benefit], \
                     d.equality_columns AS [Equality], d.inequality_columns AS [Inequality], d.included_columns AS [Include], \
                     N'CREATE INDEX [IX_' + REPLACE(REPLACE(REPLACE(OBJECT_NAME(d.object_id, d.database_id), N' ', N''), N'[', N''), N']', N'') + N'_' + CAST(d.index_handle AS nvarchar(10)) + N'] ON ' + d.statement + N' (' + ISNULL(d.equality_columns, N'') + CASE WHEN d.equality_columns IS NOT NULL AND d.inequality_columns IS NOT NULL THEN N', ' ELSE N'' END + ISNULL(d.inequality_columns, N'') + N')' + ISNULL(N' INCLUDE (' + d.included_columns + N')', N'') AS [Create Statement] \
                     FROM sys.dm_db_missing_index_details d JOIN sys.dm_db_missing_index_groups g ON g.index_handle = d.index_handle JOIN sys.dm_db_missing_index_group_stats s ON s.group_handle = g.index_group_handle \
                     WHERE d.database_id = DB_ID() ORDER BY 4 DESC"
                ),
                Some((0, 3, "")),
            )],
            Kind::Backups => vec![
                sec("Backups", format!("SELECT TOP (100) b.backup_start_date AS [Started], CASE b.type WHEN 'D' THEN N'Full' WHEN 'I' THEN N'Differential' WHEN 'L' THEN N'Log' ELSE b.type END AS [Type], DATEDIFF(SECOND, b.backup_start_date, b.backup_finish_date) AS [Seconds], CAST(b.backup_size / 1048576.0 AS decimal(18,1)) AS [Size (MB)], CAST(b.compressed_backup_size / 1048576.0 AS decimal(18,1)) AS [Compressed (MB)], m.physical_device_name AS [Device], b.user_name AS [By] FROM msdb.dbo.backupset b JOIN msdb.dbo.backupmediafamily m ON m.media_set_id = b.media_set_id WHERE b.database_name = {} ORDER BY b.backup_start_date DESC", lit(&db)), None),
                sec("Restores", format!("SELECT TOP (50) r.restore_date AS [Restored], CASE r.restore_type WHEN 'D' THEN N'Database' WHEN 'L' THEN N'Log' WHEN 'I' THEN N'Differential' ELSE r.restore_type END AS [Type], r.user_name AS [By], m.physical_device_name AS [From] FROM msdb.dbo.restorehistory r JOIN msdb.dbo.backupset b ON b.backup_set_id = r.backup_set_id JOIN msdb.dbo.backupmediafamily m ON m.media_set_id = b.media_set_id WHERE r.destination_database_name = {} ORDER BY r.restore_date DESC", lit(&db)), None),
            ],
            Kind::QsTop => {
                let (m, _) = METRICS[self.metric];
                vec![sec(
                    "Top 25 queries",
                    format!(
                        "{u}SELECT TOP (25) LEFT(REPLACE(REPLACE(qt.query_sql_text, CHAR(13), N' '), CHAR(10), N' '), 4000) AS [Query], q.query_id AS [Query ID], p.plan_id AS [Plan ID], \
                         ISNULL(OBJECT_NAME(q.object_id), N'') AS [Object], SUM(rs.count_executions) AS [Executions], \
                         CAST(SUM(rs.avg_duration * rs.count_executions) / 1000.0 AS decimal(18,1)) AS [Total Duration (ms)], \
                         CAST(SUM(rs.avg_cpu_time * rs.count_executions) / 1000.0 AS decimal(18,1)) AS [Total CPU (ms)], \
                         CAST(SUM(rs.avg_logical_io_reads * rs.count_executions) AS bigint) AS [Total Logical Reads], \
                         CAST(SUM(rs.avg_duration * rs.count_executions) / NULLIF(SUM(rs.count_executions), 0) / 1000.0 AS decimal(18,2)) AS [Avg Duration (ms)], \
                         CASE WHEN p.is_forced_plan = 1 THEN N'Yes' ELSE N'' END AS [Forced] \
                         {qs_from} WHERE {window} GROUP BY q.query_id, p.plan_id, q.object_id, p.is_forced_plan, qt.query_sql_text ORDER BY {m} DESC"
                    ),
                    Some((0, match self.metric { 0 => 5, 1 => 6, 2 => 7, _ => 4 }, "")),
                )]
            }
            Kind::QsRegressed => vec![sec(
                "Queries slower recently than before",
                format!(
                    "{u}WITH r AS (SELECT p.query_id, SUM(rs.avg_duration * rs.count_executions) / NULLIF(SUM(rs.count_executions), 0) AS d, SUM(rs.count_executions) AS n {qs_from} WHERE {window} GROUP BY p.query_id), \
                     h AS (SELECT p.query_id, SUM(rs.avg_duration * rs.count_executions) / NULLIF(SUM(rs.count_executions), 0) AS d FROM sys.query_store_runtime_stats rs \
                       JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id JOIN sys.query_store_plan p ON p.plan_id = rs.plan_id \
                       WHERE i.start_time < DATEADD(HOUR, -{h}, SYSUTCDATETIME()) AND i.start_time >= DATEADD(HOUR, -{h8}, SYSUTCDATETIME()) GROUP BY p.query_id) \
                     SELECT TOP (25) LEFT(REPLACE(REPLACE(qt.query_sql_text, CHAR(13), N' '), CHAR(10), N' '), 4000) AS [Query], r.query_id AS [Query ID], \
                     (SELECT TOP (1) p2.plan_id FROM sys.query_store_plan p2 WHERE p2.query_id = r.query_id ORDER BY p2.last_execution_time DESC) AS [Plan ID], \
                     CAST(h.d / 1000.0 AS decimal(18,2)) AS [Avg Before (ms)], CAST(r.d / 1000.0 AS decimal(18,2)) AS [Avg Recent (ms)], \
                     CAST((r.d - h.d) / 1000.0 AS decimal(18,2)) AS [Slower By (ms)], r.n AS [Recent Executions] \
                     FROM r JOIN h ON h.query_id = r.query_id JOIN sys.query_store_query q ON q.query_id = r.query_id JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id \
                     WHERE r.d > h.d * 1.2 ORDER BY (r.d - h.d) * r.n DESC",
                    h8 = h * 8
                ),
                Some((0, 5, "ms")),
            )],
            Kind::QsOverall => vec![sec(
                "Totals per interval",
                format!(
                    "{u}SELECT CONVERT(nvarchar(16), {bucket}, 120) AS [Interval (UTC)], SUM(rs.count_executions) AS [Executions], \
                     CAST(SUM(rs.avg_duration * rs.count_executions) / 1000000.0 AS decimal(18,2)) AS [Duration (s)], \
                     CAST(SUM(rs.avg_cpu_time * rs.count_executions) / 1000000.0 AS decimal(18,2)) AS [CPU (s)], \
                     CAST(SUM(rs.avg_logical_io_reads * rs.count_executions) AS bigint) AS [Logical Reads] \
                     FROM sys.query_store_runtime_stats rs JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id \
                     WHERE {window} GROUP BY {bucket} ORDER BY {bucket}",
                    bucket = if h > 48 { "CAST(CAST(i.start_time AS date) AS datetime2(0))" } else { "DATEADD(HOUR, DATEDIFF(HOUR, 0, i.start_time), CAST(0 AS datetime2(0)))" }
                ),
                Some((0, 2, "s")),
            )],
            Kind::QsForced => vec![sec(
                "Plans forced for a query",
                format!(
                    "{u}SELECT LEFT(REPLACE(REPLACE(qt.query_sql_text, CHAR(13), N' '), CHAR(10), N' '), 4000) AS [Query], q.query_id AS [Query ID], p.plan_id AS [Plan ID], \
                     p.force_failure_count AS [Force Failures], p.last_force_failure_reason_desc AS [Last Failure], p.last_execution_time AS [Last Run] \
                     FROM sys.query_store_plan p JOIN sys.query_store_query q ON q.query_id = p.query_id JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id \
                     WHERE p.is_forced_plan = 1 ORDER BY p.last_execution_time DESC"
                ),
                None,
            )],
            Kind::QsVariation => vec![sec(
                "Queries whose duration varies most",
                format!(
                    "{u}SELECT TOP (25) LEFT(REPLACE(REPLACE(qt.query_sql_text, CHAR(13), N' '), CHAR(10), N' '), 4000) AS [Query], q.query_id AS [Query ID], p.plan_id AS [Plan ID], \
                     CAST(MAX(rs.stdev_duration) / 1000.0 AS decimal(18,2)) AS [Std Dev Duration (ms)], CAST(AVG(rs.avg_duration) / 1000.0 AS decimal(18,2)) AS [Avg Duration (ms)], \
                     CAST(MAX(rs.max_duration) / 1000.0 AS decimal(18,2)) AS [Max Duration (ms)], SUM(rs.count_executions) AS [Executions] \
                     {qs_from} WHERE {window} GROUP BY q.query_id, p.plan_id, qt.query_sql_text HAVING SUM(rs.count_executions) > 1 ORDER BY MAX(rs.stdev_duration) DESC"
                ),
                Some((0, 3, "ms")),
            )],
            Kind::QsWaits => vec![
                sec(
                    "Wait time by category",
                    format!(
                        "{u}SELECT ws.wait_category_desc AS [Category], CAST(SUM(ws.total_query_wait_time_ms) / 1000.0 AS decimal(18,1)) AS [Wait (s)] FROM sys.query_store_wait_stats ws \
                         JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = ws.runtime_stats_interval_id WHERE {window} GROUP BY ws.wait_category_desc ORDER BY 2 DESC"
                    ),
                    Some((0, 1, "s")),
                ),
                sec(
                    "Queries that waited longest",
                    format!(
                        "{u}SELECT TOP (25) LEFT(REPLACE(REPLACE(qt.query_sql_text, CHAR(13), N' '), CHAR(10), N' '), 4000) AS [Query], q.query_id AS [Query ID], p.plan_id AS [Plan ID], ws.wait_category_desc AS [Category], \
                         CAST(SUM(ws.total_query_wait_time_ms) / 1000.0 AS decimal(18,1)) AS [Wait (s)] FROM sys.query_store_wait_stats ws \
                         JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = ws.runtime_stats_interval_id JOIN sys.query_store_plan p ON p.plan_id = ws.plan_id \
                         JOIN sys.query_store_query q ON q.query_id = p.query_id JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id \
                         WHERE {window} GROUP BY q.query_id, p.plan_id, ws.wait_category_desc, qt.query_sql_text ORDER BY 5 DESC"
                    ),
                    None,
                ),
            ],
        };
    }

    fn run_all(&mut self, cx: &mut Cx) {
        self.build();
        self.show_plan = false;
        if self.is_qs() {
            let u = self.db.as_deref().map(|d| format!("USE {};\n", quote(d))).unwrap_or_default();
            cx.run("qsstate", format!("{u}SELECT actual_state_desc FROM sys.database_query_store_options"));
        }
        for (i, s) in self.sections.iter_mut().enumerate() {
            s.set = None;
            s.error = None;
            s.sel = None;
            cx.run(&i.to_string(), s.sql.clone());
        }
    }

    /// Fill a section directly (screenshots and tests).
    pub fn fill(&mut self, i: usize, set: ResultSet) {
        if let Some(s) = self.sections.get_mut(i) {
            s.set = Some(set);
        }
        self.loaded_at = Some(chrono::Local::now());
    }

    fn selected_ids(&self) -> Option<(String, String, String)> {
        for s in &self.sections {
            let (Some(set), Some((r, _))) = (&s.set, s.sel) else { continue };
            let q = set.columns.iter().position(|c| c == "Query ID")?;
            let p = set.columns.iter().position(|c| c == "Plan ID")?;
            let text = set.columns.iter().position(|c| c == "Query").map(|t| set.cell(r, t).to_string()).unwrap_or_default();
            return Some((set.cell(r, q).to_string(), set.cell(r, p).to_string(), text));
        }
        None
    }
}

impl Page for Report {
    fn title(&self) -> String {
        match &self.db {
            Some(d) => format!("{} – {d}", report_name(self.kind)),
            None => report_name(self.kind).to_string(),
        }
    }
    fn start(&mut self, cx: &mut Cx) {
        self.run_all(cx);
    }
    fn done(&mut self, d: Done, _cx: &mut Cx) {
        if d.tag == "qsstate" {
            let st = d.set(0);
            if d.ok() && (st.rows.is_empty() || st.cell(0, 0) == "OFF") {
                self.status = "Query Store is off for this database. Turn it on in Database Properties › Query Store.".into();
            }
            return;
        }
        if d.tag == "plan" {
            match d.errors.first() {
                Some(e) => self.status = format!("Error: {e}"),
                None => match Plan::new(d.set(0).cell(0, 0).to_string()) {
                    Ok(p) => {
                        self.plan = Some(p);
                        self.show_plan = true;
                    }
                    Err(e) => self.status = format!("Error: could not read the plan: {e}"),
                },
            }
            return;
        }
        if d.tag == "force" {
            self.status = match d.errors.first() {
                Some(e) => format!("Error: {e}"),
                None => "Done. Press Refresh to see the change.".into(),
            };
            return;
        }
        if let Ok(i) = d.tag.parse::<usize>() {
            if let Some(s) = self.sections.get_mut(i) {
                s.error = d.errors.first().cloned();
                s.set = d.sets.into_iter().next().or(Some(ResultSet::default()));
            }
            self.loaded_at = Some(chrono::Local::now());
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        let mut rerun = false;
        ui.horizontal(|ui| {
            ui.heading(report_name(self.kind));
            ui.label(RichText::new(match &self.db {
                Some(d) => format!("{} › {d}", cx.server),
                None => cx.server.clone(),
            }).weak());
            if let Some(t) = self.loaded_at {
                ui.label(RichText::new(format!("at {}", t.format("%H:%M:%S"))).weak().small());
            }
            if cx.busy {
                ui.spinner();
            }
        });
        ui.horizontal(|ui| {
            if ui.add_enabled(cx.ready, egui::Button::new("⟳ Refresh")).clicked() {
                rerun = true;
            }
            if self.is_qs() && !matches!(self.kind, Kind::QsForced) {
                ui.label("Time window");
                let before = self.hours;
                egui::ComboBox::from_id_salt("qs_hours").width(110.0).selected_text(hours_label(self.hours)).show_ui(ui, |ui| {
                    for h in [1u32, 6, 24, 24 * 7, 24 * 30] {
                        ui.selectable_value(&mut self.hours, h, hours_label(h));
                    }
                });
                if before != self.hours {
                    rerun = true;
                }
            }
            if self.kind == Kind::QsTop {
                ui.label("Rank by");
                let before = self.metric;
                egui::ComboBox::from_id_salt("qs_metric").width(130.0).selected_text(METRICS[self.metric].1).show_ui(ui, |ui| {
                    for (i, (_, l)) in METRICS.iter().enumerate() {
                        ui.selectable_value(&mut self.metric, i, *l);
                    }
                });
                if before != self.metric {
                    rerun = true;
                }
            }
            if self.is_qs() {
                ui.separator();
                let ids = self.selected_ids();
                let on = ids.is_some() && cx.ready;
                let u = self.db.as_deref().map(|d| format!("USE {};\n", quote(d))).unwrap_or_default();
                if ui.add_enabled(on, egui::Button::new("Show Plan")).clicked() {
                    if let Some((_, p, _)) = &ids {
                        self.plan_title = format!("Plan {p}");
                        cx.run("plan", format!("{u}SELECT query_plan FROM sys.query_store_plan WHERE plan_id = {}", p.parse::<i64>().unwrap_or(0)));
                    }
                }
                if ui.add_enabled(on, egui::Button::new("Force Plan")).on_hover_text("Always use this plan for this query").clicked() {
                    if let Some((q, p, _)) = &ids {
                        cx.run("force", format!("{u}EXEC sys.sp_query_store_force_plan @query_id = {}, @plan_id = {}", q.parse::<i64>().unwrap_or(0), p.parse::<i64>().unwrap_or(0)));
                    }
                }
                if ui.add_enabled(on, egui::Button::new("Unforce Plan")).clicked() {
                    if let Some((q, p, _)) = &ids {
                        cx.run("force", format!("{u}EXEC sys.sp_query_store_unforce_plan @query_id = {}, @plan_id = {}", q.parse::<i64>().unwrap_or(0), p.parse::<i64>().unwrap_or(0)));
                    }
                }
                if ui.add_enabled(ids.is_some(), egui::Button::new("Open Query")).clicked() {
                    if let Some((q, _, text)) = &ids {
                        cx.script(self.db.as_deref(), format!("-- Query Store query {q}\n{text}\n"), &format!("Query {q}.sql"));
                    }
                }
                if self.plan.is_some() {
                    ui.separator();
                    ui.selectable_value(&mut self.show_plan, false, "Report");
                    ui.selectable_value(&mut self.show_plan, true, self.plan_title.clone());
                }
            }
        });
        if !self.status.is_empty() {
            let err = self.status.starts_with("Error");
            ui.colored_label(if err { Color32::from_rgb(0xC0, 0x40, 0x40) } else { ui.visuals().weak_text_color() }, &self.status);
        }
        ui.separator();
        if rerun {
            self.status.clear();
            self.run_all(cx);
        }
        if self.show_plan {
            if let Some(p) = &mut self.plan {
                crate::plan::show(ui, p, egui::Id::unique("qs_plan"));
                return;
            }
        }
        let colors = [Color32::from_rgb(0x3D, 0x7E, 0xD8), Color32::from_rgb(0x2E, 0xA0, 0x8E), Color32::from_rgb(0xC8, 0x6A, 0x2E), Color32::from_rgb(0x8E, 0x5C, 0xC8)];
        let mut copy = None;
        egui::ScrollArea::vertical().id_salt("report").auto_shrink([false, false]).show(ui, |ui| {
            for (si, s) in self.sections.iter_mut().enumerate() {
                ui.add_space(6.0);
                ui.label(RichText::new(s.title).strong().size(15.0));
                if let Some(e) = &s.error {
                    ui.colored_label(Color32::from_rgb(0xC0, 0x40, 0x40), e.lines().next().unwrap_or(""));
                    continue;
                }
                let Some(set) = &s.set else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Loading…").weak());
                    });
                    continue;
                };
                if set.rows.is_empty() {
                    ui.label(RichText::new("No data.").weak());
                    continue;
                }
                if let Some((lc, vc, unit)) = s.chart {
                    let rows: Vec<(String, f64)> = set.rows.iter().take(15).enumerate().map(|(r, _)| (set.cell(r, lc).to_string(), set.cell(r, vc).parse::<f64>().unwrap_or(0.0))).collect();
                    ui.label(RichText::new(format!("{} by {}", set.columns.get(vc).cloned().unwrap_or_default(), set.columns.get(lc).cloned().unwrap_or_default())).weak().small());
                    bar_chart(ui, &rows, unit, colors[si % colors.len()]);
                    ui.add_space(4.0);
                }
                let h = (set.rows.len() as f32 * 22.0 + 34.0).min(320.0);
                let out = grid::show(ui, egui::Id::unique(("rep_grid", si)), set, h, s.sel, &grid::GridOpts { row_select: true, ..Default::default() }, &mut |ui, r, c| {
                    if let Some(t) = grid::copy_menu(ui, set, r, c) {
                        copy = Some(t);
                    }
                });
                if let Some(rc) = out.clicked {
                    s.sel = Some(rc);
                }
            }
        });
        if let Some(c) = copy {
            cx.out.push(crate::task::TaskOut::Copy(c));
        }
        // Only one selected row across sections.
        let last = self.sections.iter().rposition(|s| s.sel.is_some());
        if let Some(l) = last {
            for (i, s) in self.sections.iter_mut().enumerate() {
                if i != l && s.sel.is_some() && self.kind != Kind::QsWaits {
                    s.sel = None;
                }
            }
        }
    }
}

fn hours_label(h: u32) -> String {
    match h {
        1 => "Last hour".into(),
        24 => "Last day".into(),
        168 => "Last week".into(),
        720 => "Last month".into(),
        h => format!("Last {h} hours"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_report_has_sql_and_a_name() {
        for (k, _) in SERVER_REPORTS.iter().chain(DATABASE_REPORTS).chain(QUERY_STORE_REPORTS) {
            let r = Report::new(*k, Some("Sales"));
            assert!(!r.sections.is_empty(), "{k:?}");
            assert!(r.sections.iter().all(|s| s.sql.contains("SELECT")), "{k:?}");
            assert_eq!(kind_from_key(&format!("{k:?}")), Some(*k));
        }
    }
    #[test]
    fn query_store_window_and_metric_change_the_query() {
        let mut r = Report::new(Kind::QsTop, Some("Sales"));
        assert!(r.sections[0].sql.contains("DATEADD(HOUR, -24,") && r.sections[0].sql.contains("ORDER BY [Total Duration (ms)] DESC"));
        r.hours = 168;
        r.metric = 1;
        r.build();
        assert!(r.sections[0].sql.contains("DATEADD(HOUR, -168,") && r.sections[0].sql.contains("ORDER BY [Total CPU (ms)] DESC"));
        assert!(r.sections[0].sql.starts_with("USE [Sales];"));
    }
}
