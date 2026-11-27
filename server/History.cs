using System.Buffers.Binary;
using System.Text.Json.Serialization;
using Microsoft.AspNetCore.Mvc;
using Npgsql;
using NpgsqlTypes;

static class HistoryEndpoints
{
    internal static void MapClipboardHistory(this WebApplication app)
    {
        var routes = app.MapGroup("/api/history");
        routes.MapPost("/upload", async (HistoryBatch batch, HttpRequest request, Store auth, HistoryStore store, CancellationToken ct) =>
        {
            if (await auth.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
            if (batch.Records is not { Length: >= 1 and <= 20 } || batch.Records.Any(record => record is null || !record.Valid()) ||
                batch.Records.Length > 1 && batch.Records.Any(record => record.ImagePng is not null))
                return Results.BadRequest(new { error = "Invalid history records" });
            await store.Upload(account, batch.Records, ct);
            return Results.Ok(new { accepted = batch.Records.Select(record => record.Id) });
        }).WithMetadata(new RequestSizeLimitAttribute(8 * 1024 * 1024));
        routes.MapGet("/changes", async (long cursor, int limit, bool? images, HttpRequest request, Store auth, HistoryStore store, CancellationToken ct) =>
        {
            if (await auth.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
            if (cursor < 0 || limit is < 1 or > 100) return Results.BadRequest(new { error = "Invalid history cursor or limit" });
            var page = await store.Changes(account, cursor, limit, images == true, ct);
            return page is null ? Results.BadRequest(new { error = "History cursor is ahead of the account" }) : Results.Ok(page);
        });
        routes.MapPost("/clear-scope", async (HttpRequest request, Store auth, HistoryStore store, CancellationToken ct) =>
        {
            if (await auth.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
            return Results.Ok(new { through = await store.Scope(account, ct) });
        });
        routes.MapPost("/clear", async (HistoryClear clear, HttpRequest request, Store auth, HistoryStore store, CancellationToken ct) =>
        {
            if (await auth.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
            if (clear.OperationId == Guid.Empty || clear.Through < 0 || !await store.Clear(account, clear, ct))
                return Results.BadRequest(new { error = "Invalid history clear scope" });
            return Results.Ok(new { cleared = true });
        });
    }
}

record HistoryUpload(Guid Id, Guid DeviceId, string DeviceName, string Text, DateTimeOffset RecordedAt, byte[]? ImagePng, bool Manual = false)
{
    internal const int MaxImageBytes = 5 * 1024 * 1024;

    internal bool Valid() => Id != Guid.Empty && DeviceId != Guid.Empty && RecordedAt != default &&
        DeviceName is { Length: > 0 and <= 80 } && !string.IsNullOrWhiteSpace(DeviceName) && !DeviceName.Contains('\0') &&
        (ImagePng is null
            ? !Manual && Text is { Length: > 0 and <= 16384 } && !string.IsNullOrWhiteSpace(Text) && !Text.Contains('\0')
            : Text == "" && ValidPng(ImagePng));

    internal static bool ValidPng(ReadOnlySpan<byte> bytes)
    {
        if (bytes.Length is < 45 or > MaxImageBytes ||
            !bytes[..16].SequenceEqual(new byte[] { 137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82 })) return false;
        var width = BinaryPrimitives.ReadUInt32BigEndian(bytes[16..20]);
        var height = BinaryPrimitives.ReadUInt32BigEndian(bytes[20..24]);
        return width > 0 && height > 0 && (ulong)width * height <= 64_000_000;
    }
}
record HistoryBatch(HistoryUpload[] Records);
record HistoryClear(Guid OperationId, [property: JsonRequired] long Through);
record HistoryRecord(Guid Id, Guid DeviceId, string DeviceName, string Text, DateTime RecordedAt, DateTime ExpiresAt,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] byte[]? ImagePng,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] bool Manual);
record HistoryChange(Guid Id, HistoryRecord? Record, string? Reason);
record HistoryPage(List<HistoryChange> Changes, long Cursor, bool HasMore);

sealed class HistoryStore(NpgsqlDataSource source)
{
    internal async Task Initialize()
    {
        await using var cmd = source.CreateCommand("""
            CREATE TABLE IF NOT EXISTS history_state (
                account_id uuid PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, sequence bigint NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS history_records (
                account_id uuid NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                id uuid NOT NULL, created_sequence bigint NOT NULL,
                device_id uuid, device_name text, body text, recorded_at timestamptz, expires_at timestamptz,
                reason text, PRIMARY KEY(account_id,id), UNIQUE(account_id,created_sequence)
            );
            ALTER TABLE history_records ADD COLUMN IF NOT EXISTS image_png bytea,
                ADD COLUMN IF NOT EXISTS manual boolean NOT NULL DEFAULT false;
            CREATE INDEX IF NOT EXISTS history_due ON history_records(expires_at,account_id) WHERE expires_at IS NOT NULL;
            CREATE TABLE IF NOT EXISTS history_changes (
                account_id uuid NOT NULL, sequence bigint NOT NULL, id uuid NOT NULL, PRIMARY KEY(account_id,sequence),
                FOREIGN KEY(account_id,id) REFERENCES history_records(account_id,id) ON DELETE CASCADE
            );
            CREATE TABLE IF NOT EXISTS history_clear_receipts (
                account_id uuid NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, operation_id uuid NOT NULL,
                through_sequence bigint NOT NULL, PRIMARY KEY(account_id,operation_id)
            );
            """);
        await cmd.ExecuteNonQueryAsync();
    }

    internal async Task Upload(Guid account, HistoryUpload[] records, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        var sequence = await Lock(db, tx, account, ct);
        foreach (var record in records)
        {
            await using var cmd = Command(db, tx, """
                WITH added AS (
                    INSERT INTO history_records(account_id,id,created_sequence,device_id,device_name,body,recorded_at,expires_at,image_png,manual)
                    VALUES($1,$2,$3,$4,$5,$6,$7,clock_timestamp()+interval '24 hours',$8,$9) ON CONFLICT(account_id,id) DO NOTHING RETURNING id
                )
                INSERT INTO history_changes SELECT $1,$3,id FROM added
                """, account, record.Id, sequence + 1, record.DeviceId, record.DeviceName, record.Text, record.RecordedAt.UtcDateTime);
            cmd.Parameters.Add(new NpgsqlParameter { NpgsqlDbType = NpgsqlDbType.Bytea, Value = (object?)record.ImagePng ?? DBNull.Value });
            cmd.Parameters.Add(new NpgsqlParameter { Value = record.Manual });
            sequence += await cmd.ExecuteNonQueryAsync(ct);
        }
        await SetSequence(db, tx, account, sequence, ct);
        await tx.CommitAsync(ct);
    }

    internal async Task<long> Scope(Guid account, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        var sequence = await Lock(db, tx, account, ct);
        await tx.CommitAsync(ct);
        return sequence;
    }

    internal async Task<bool> Clear(Guid account, HistoryClear clear, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        var sequence = await Lock(db, tx, account, ct);
        if (clear.Through > sequence) return false;
        await using var receipt = Command(db, tx, """
            INSERT INTO history_clear_receipts VALUES ($1,$2,$3) ON CONFLICT DO NOTHING
            """, account, clear.OperationId, clear.Through);
        if (await receipt.ExecuteNonQueryAsync(ct) != 0)
            await Tombstone(db, tx, account, sequence, clear.Through, ct);
        await tx.CommitAsync(ct);
        return true;
    }

    internal async Task<HistoryPage?> Changes(Guid account, long cursor, int limit, bool images, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        var sequence = await Lock(db, tx, account, ct);
        if (cursor > sequence) return null;
        await Tombstone(db, tx, account, sequence, null, ct);
        await using var cmd = Command(db, tx, """
            WITH page AS (
                SELECT c.sequence,r.id,r.device_id,r.device_name,r.body,r.recorded_at,r.expires_at,r.reason,r.image_png,r.manual,
                    sum(CASE WHEN $4 THEN coalesce(octet_length(r.image_png),0) ELSE 0 END) OVER (ORDER BY c.sequence) AS image_bytes
                FROM history_changes c JOIN history_records r ON (c.account_id,c.id)=(r.account_id,r.id)
                WHERE c.account_id=$1 AND c.sequence>$2 ORDER BY c.sequence LIMIT $3
            )
            SELECT sequence,id,device_id,device_name,body,recorded_at,expires_at,reason,
                CASE WHEN $4 AND image_bytes<=$5 THEN image_png END,image_png IS NOT NULL,manual,image_bytes>$5
            FROM page ORDER BY sequence
            """, account, cursor, limit + 1, images, HistoryUpload.MaxImageBytes);
        var changes = new List<HistoryChange>(limit);
        var more = false;
        await using (var reader = await cmd.ExecuteReaderAsync(ct))
        {
            while (await reader.ReadAsync(ct))
            {
                if (changes.Count == limit || reader.GetBoolean(11)) { more = true; break; }
                var image = reader.IsDBNull(8) ? null : reader.GetFieldValue<byte[]>(8);
                cursor = reader.GetInt64(0);
                var id = reader.GetGuid(1);
                changes.Add(!images && reader.GetBoolean(9)
                    ? new HistoryChange(id, null, "expired")
                    : reader.IsDBNull(7)
                    ? new HistoryChange(id, new HistoryRecord(id, reader.GetGuid(2), reader.GetString(3),
                        reader.GetString(4), reader.GetDateTime(5), reader.GetDateTime(6), image, reader.GetBoolean(10)), null)
                    : new HistoryChange(id, null, reader.GetString(7)));
            }
        }
        await tx.CommitAsync(ct);
        return new HistoryPage(changes, cursor, more);
    }

    internal async Task Sweep(CancellationToken ct)
    {
        var accounts = new List<Guid>();
        await using var db = await source.OpenConnectionAsync(ct);
        await using (var cmd = Command(db, null, "SELECT DISTINCT account_id FROM history_records WHERE expires_at<=clock_timestamp()"))
        await using (var reader = await cmd.ExecuteReaderAsync(ct))
            while (await reader.ReadAsync(ct)) accounts.Add(reader.GetGuid(0));
        foreach (var account in accounts)
        {
            await using var tx = await db.BeginTransactionAsync(ct);
            var sequence = await Lock(db, tx, account, ct);
            await Tombstone(db, tx, account, sequence, null, ct);
            await tx.CommitAsync(ct);
        }
    }

    private static async Task Tombstone(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, long sequence, long? through, CancellationToken ct)
    {
        var predicate = through is null ? "expires_at<=clock_timestamp()" : "NOT manual AND created_sequence<=$4 AND reason IS DISTINCT FROM 'cleared'";
        await using var cmd = Command(db, tx, $"""
            WITH removed AS (
                UPDATE history_records SET device_id=NULL, device_name=NULL, body=NULL, image_png=NULL, recorded_at=NULL, expires_at=NULL, reason=$3
                WHERE account_id=$1 AND {predicate} RETURNING id,created_sequence
            ), additions AS (
                INSERT INTO history_changes SELECT $1,$2+row_number() OVER(ORDER BY created_sequence),id FROM removed RETURNING sequence
            )
            UPDATE history_state SET sequence=(SELECT COALESCE(max(sequence),$2) FROM additions) WHERE account_id=$1
            """, account, sequence, through is null ? "expired" : "cleared");
        if (through is long cutoff) cmd.Parameters.Add(new NpgsqlParameter { Value = cutoff });
        await cmd.ExecuteNonQueryAsync(ct);
    }

    private static async Task<long> Lock(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, CancellationToken ct)
    {
        await using var add = Command(db, tx, "INSERT INTO history_state(account_id) VALUES($1) ON CONFLICT DO NOTHING", account);
        await add.ExecuteNonQueryAsync(ct);
        await using var read = Command(db, tx, "SELECT sequence FROM history_state WHERE account_id=$1 FOR UPDATE", account);
        return (long)(await read.ExecuteScalarAsync(ct))!;
    }

    private static async Task SetSequence(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, long sequence, CancellationToken ct)
    {
        await using var cmd = Command(db, tx, "UPDATE history_state SET sequence=$2 WHERE account_id=$1", account, sequence);
        await cmd.ExecuteNonQueryAsync(ct);
    }

    private static NpgsqlCommand Command(NpgsqlConnection db, NpgsqlTransaction? tx, string sql, params object[] values)
    {
        var cmd = new NpgsqlCommand(sql, db, tx);
        foreach (var value in values) cmd.Parameters.Add(new NpgsqlParameter { Value = value });
        return cmd;
    }
}
