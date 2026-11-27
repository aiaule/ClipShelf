using System.Text.Json.Serialization;
using Microsoft.AspNetCore.Mvc;
using Npgsql;

static class ImageLibraryEndpoints
{
    internal static void MapImageLibrary(this WebApplication app)
    {
        var routes = app.MapGroup("/api/image-library");
        async Task<IResult> ApplyImage(ImageOperation operation, HttpRequest request, Store auth, ImageLibraryStore store, CancellationToken ct)
        {
            if (await auth.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
            var device = Store.Device(request);
            if (!operation.Valid() || operation.Visibility == "device" && device is null)
                return Results.BadRequest(new { error = "Invalid image library operation" });
            var hidden = await store.Apply(account, device, operation, ct);
            return device is not null && hidden
                ? Results.Ok(new { accepted = operation.OperationId, hidden = true })
                : Results.Ok(new { accepted = operation.OperationId });
        }
        routes.MapPost("/operations", ApplyImage).WithMetadata(new RequestSizeLimitAttribute(8 * 1024 * 1024));
        routes.MapPost("/device-operations", ApplyImage).WithMetadata(new RequestSizeLimitAttribute(8 * 1024 * 1024));
        routes.MapGet("/changes", async (long cursor, int limit, HttpRequest request, Store auth, ImageLibraryStore store, CancellationToken ct) =>
        {
            if (await auth.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
            if (cursor < 0 || limit is < 1 or > 100) return Results.BadRequest(new { error = "Invalid image library cursor or limit" });
            var page = await store.Changes(account, Store.Device(request), cursor, limit, ct);
            return page is null ? Results.BadRequest(new { error = "Image library cursor is ahead of the account" }) : Results.Ok(page);
        });
    }
}

record ImageOperation(Guid OperationId, Guid Id, string? Kind, string? Name, byte[]? ImagePng, DateTimeOffset? RecordedAt,
    string? Visibility = null)
{
    internal bool Valid()
    {
        if (OperationId == Guid.Empty || Id == Guid.Empty) return false;
        var named = Name is { Length: > 0 and <= 240 } && Name == Name.Trim() && !Name.Contains('\0');
        return Kind switch
        {
            "favorite" => named && ImagePng is not null && HistoryUpload.ValidPng(ImagePng) && RecordedAt is { } date && date != default &&
                (Visibility is null or "shared" or "device"),
            "editFavorite" => named && ImagePng is null && RecordedAt is null && (Visibility is "shared" or "device"),
            "renameFavorite" or "renameHistory" => named && ImagePng is null && RecordedAt is null && Visibility is null,
            "removeFavorite" => Name is null && ImagePng is null && RecordedAt is null && Visibility is null,
            _ => false,
        };
    }
}

record ImageChange(Guid Id, string Kind,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string? Name,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] byte[]? ImagePng,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] DateTime? RecordedAt,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string? Visibility = null,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] bool Hidden = false);
record ImagePage(List<ImageChange> Changes, long Cursor, bool HasMore);

sealed class ImageLibraryStore(NpgsqlDataSource source)
{
    internal async Task Initialize()
    {
        await using var cmd = source.CreateCommand("""
            CREATE TABLE IF NOT EXISTS image_library_state (
                account_id uuid PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, sequence bigint NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS image_library_entries (
                account_id uuid NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, id uuid NOT NULL,
                favorite boolean NOT NULL, sequence bigint NOT NULL, name text, image_png bytea, recorded_at timestamptz,
                PRIMARY KEY(account_id,favorite,id), UNIQUE(account_id,sequence)
            );
            ALTER TABLE image_library_entries ADD COLUMN IF NOT EXISTS visible_device uuid;
            CREATE TABLE IF NOT EXISTS image_library_receipts (
                account_id uuid NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, operation_id uuid NOT NULL,
                PRIMARY KEY(account_id,operation_id)
            );
            ALTER TABLE image_library_receipts ADD COLUMN IF NOT EXISTS hidden boolean NOT NULL DEFAULT false;
            """);
        await cmd.ExecuteNonQueryAsync();
    }

    internal async Task<bool> Apply(Guid account, Guid? device, ImageOperation operation, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        var sequence = await Lock(db, tx, account, ct);
        var hidden = false;
        await using var receipt = Command(db, tx, "INSERT INTO image_library_receipts(account_id,operation_id) VALUES($1,$2) ON CONFLICT DO NOTHING", account, operation.OperationId);
        if (await receipt.ExecuteNonQueryAsync(ct) != 0)
        {
            var sender = device ?? Guid.Empty;
            var scope = operation.Visibility == "device" ? sender : Guid.Empty;
            if (operation.Kind != "renameHistory")
            {
                await using var check = Command(db, tx, """
                    SELECT EXISTS(SELECT FROM image_library_entries WHERE account_id=$1 AND id=$2 AND favorite AND visible_device<>$3)
                    """, account, operation.Id, sender);
                hidden = (bool)(await check.ExecuteScalarAsync(ct))!;
            }
            if (hidden)
            {
                await using var mark = Command(db, tx, "UPDATE image_library_receipts SET hidden=true WHERE account_id=$1 AND operation_id=$2", account, operation.OperationId);
                await mark.ExecuteNonQueryAsync(ct);
            }
            else
            {
                await using var write = operation.Kind switch
                {
                    "favorite" => Command(db, tx, """
                        INSERT INTO image_library_entries(account_id,id,favorite,sequence,name,image_png,recorded_at,visible_device)
                        VALUES($1,$2,true,$3,$4,$5,$6,nullif($7,$8))
                        ON CONFLICT(account_id,favorite,id) DO UPDATE SET sequence=excluded.sequence,name=excluded.name,
                            image_png=excluded.image_png,recorded_at=excluded.recorded_at,
                            visible_device=coalesce(image_library_entries.visible_device,excluded.visible_device)
                        """, account, operation.Id, sequence + 1, operation.Name!, operation.ImagePng!, operation.RecordedAt!.Value.UtcDateTime,
                        scope, Guid.Empty),
                    "editFavorite" => Command(db, tx, """
                        UPDATE image_library_entries SET sequence=$3,name=$4,visible_device=nullif($5,$6)
                        WHERE account_id=$1 AND id=$2 AND favorite AND name IS NOT NULL
                        """, account, operation.Id, sequence + 1, operation.Name!, scope, Guid.Empty),
                    "renameFavorite" => Command(db, tx, """
                        UPDATE image_library_entries SET sequence=$3,name=$4
                        WHERE account_id=$1 AND id=$2 AND favorite AND name IS NOT NULL
                        """, account, operation.Id, sequence + 1, operation.Name!),
                    "removeFavorite" => Command(db, tx, """
                        UPDATE image_library_entries SET sequence=$3,name=NULL,image_png=NULL,recorded_at=NULL
                        WHERE account_id=$1 AND id=$2 AND favorite AND name IS NOT NULL
                        """, account, operation.Id, sequence + 1),
                    _ => Command(db, tx, """
                        INSERT INTO image_library_entries(account_id,id,favorite,sequence,name)
                        SELECT $1,$2,false,$3,$4 FROM history_records WHERE account_id=$1 AND id=$2 AND expires_at>clock_timestamp() AND image_png IS NOT NULL
                        ON CONFLICT(account_id,favorite,id) DO UPDATE SET sequence=excluded.sequence,name=excluded.name
                        """, account, operation.Id, sequence + 1, operation.Name!),
                };
                if (await write.ExecuteNonQueryAsync(ct) != 0)
                {
                    await using var advance = Command(db, tx, "UPDATE image_library_state SET sequence=$2 WHERE account_id=$1", account, sequence + 1);
                    await advance.ExecuteNonQueryAsync(ct);
                }
            }
        }
        else
        {
            await using var replay = Command(db, tx, "SELECT hidden FROM image_library_receipts WHERE account_id=$1 AND operation_id=$2", account, operation.OperationId);
            hidden = (bool)(await replay.ExecuteScalarAsync(ct))!;
        }
        await tx.CommitAsync(ct);
        return hidden;
    }

    internal async Task<ImagePage?> Changes(Guid account, Guid? device, long cursor, int limit, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        var sequence = await Lock(db, tx, account, ct);
        if (cursor > sequence) return null;
        await using var purge = Command(db, tx, """
            DELETE FROM image_library_entries AS names WHERE names.account_id=$1 AND NOT names.favorite AND NOT EXISTS (
                SELECT 1 FROM history_records AS history WHERE (history.account_id,history.id)=(names.account_id,names.id)
                    AND history.expires_at>clock_timestamp() AND history.image_png IS NOT NULL
            )
            """, account);
        await purge.ExecuteNonQueryAsync(ct);
        await using var read = Command(db, tx, """
            WITH page AS (
                SELECT *,visible_device IS NOT NULL AND visible_device<>$5 AS hidden,
                    sum(CASE WHEN visible_device IS NULL OR visible_device=$5 THEN coalesce(octet_length(image_png),0) ELSE 0 END)
                        OVER (ORDER BY sequence) AS bytes
                FROM image_library_entries WHERE account_id=$1 AND sequence>$2 ORDER BY sequence LIMIT $3
            )
            SELECT sequence,id,favorite,CASE WHEN NOT hidden THEN name END,CASE WHEN NOT hidden AND bytes<=$4 THEN image_png END,
                CASE WHEN NOT hidden THEN recorded_at END,bytes>$4,hidden,visible_device IS NOT NULL
            FROM page ORDER BY sequence
            """, account, cursor, limit + 1, HistoryUpload.MaxImageBytes, device ?? Guid.Empty);
        var changes = new List<ImageChange>(limit);
        var more = false;
        await using (var reader = await read.ExecuteReaderAsync(ct))
        {
            while (await reader.ReadAsync(ct))
            {
                if (changes.Count == limit || reader.GetBoolean(6)) { more = true; break; }
                cursor = reader.GetInt64(0);
                var hidden = reader.GetBoolean(7);
                changes.Add(new ImageChange(reader.GetGuid(1), reader.GetBoolean(2) ? "favorite" : "historyName",
                    reader.IsDBNull(3) ? null : reader.GetString(3), reader.IsDBNull(4) ? null : reader.GetFieldValue<byte[]>(4),
                    reader.IsDBNull(5) ? null : reader.GetDateTime(5),
                    !hidden && !reader.IsDBNull(3) && reader.GetBoolean(8) ? "device" : null, hidden && device is not null));
            }
        }
        await tx.CommitAsync(ct);
        return new ImagePage(changes, more ? cursor : sequence, more);
    }

    private static async Task<long> Lock(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, CancellationToken ct)
    {
        await using var ensure = Command(db, tx, "INSERT INTO image_library_state(account_id) VALUES($1) ON CONFLICT DO NOTHING", account);
        await ensure.ExecuteNonQueryAsync(ct);
        await using var read = Command(db, tx, "SELECT sequence FROM image_library_state WHERE account_id=$1 FOR UPDATE", account);
        return (long)(await read.ExecuteScalarAsync(ct))!;
    }

    private static NpgsqlCommand Command(NpgsqlConnection db, NpgsqlTransaction tx, string sql, params object[] args)
    {
        var cmd = new NpgsqlCommand(sql, db, tx);
        foreach (var value in args) cmd.Parameters.Add(new NpgsqlParameter { Value = value });
        return cmd;
    }
}
