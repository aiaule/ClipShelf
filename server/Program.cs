using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading.RateLimiting;
using Microsoft.AspNetCore.Identity;
using Microsoft.AspNetCore.RateLimiting;
using Npgsql;
using NpgsqlTypes;

var builder = WebApplication.CreateBuilder();
builder.WebHost.ConfigureKestrel(options => options.Limits.MaxRequestBodySize = 3 * 1024 * 1024);
var connection = new NpgsqlConnectionStringBuilder(builder.Configuration.GetConnectionString("Database")
    ?? throw new InvalidOperationException("Missing ConnectionStrings__Database"));
var dataSource = NpgsqlDataSource.Create(connection.ConnectionString);
builder.Services.AddSingleton(dataSource);
builder.Services.AddSingleton<Store>();
builder.Services.AddSingleton<HistoryStore>();
builder.Services.AddSingleton<ImageLibraryStore>();
builder.Services.AddHostedService<ExpiryWorker>();
builder.Services.AddRateLimiter(options =>
{
    options.RejectionStatusCode = StatusCodes.Status429TooManyRequests;
    options.AddPolicy("login", context => RateLimitPartition.GetFixedWindowLimiter(
        context.Connection.RemoteIpAddress?.ToString() ?? "local",
        _ => new FixedWindowRateLimiterOptions { PermitLimit = 12, Window = TimeSpan.FromMinutes(1) }));
});
var app = builder.Build();
var store = app.Services.GetRequiredService<Store>();
await store.Initialize();
await app.Services.GetRequiredService<HistoryStore>().Initialize();
await app.Services.GetRequiredService<ImageLibraryStore>().Initialize();
if (args.Length != 0)
{
    if (args is not ["create-user", var name] || !Store.ValidName(name))
        throw new ArgumentException("Usage: create-user <username>; provide the password on stdin.");
    var password = await Console.In.ReadLineAsync();
    if (password is not { Length: >= 12 and <= 256 })
        throw new ArgumentException("Password must be 12–256 characters.");
    await store.CreateUser(name, password);
    Console.WriteLine("Account created.");
    await app.DisposeAsync();
    return;
}

app.Use(async (context, next) =>
{
    if (context.Request.Path.StartsWithSegments("/api")) context.Response.Headers.CacheControl = "no-store";
    await next(context);
});
app.UseRateLimiter();
app.MapGet("/health", async (Store db, CancellationToken ct) =>
{
    await db.Ping(ct);
    return Results.Ok(new { status = "ok" });
});
app.MapPost("/api/login", async (Login input, Store db, CancellationToken ct) =>
{
    if (!Store.ValidName(input.Username) || input.Password is not { Length: >= 12 and <= 256 })
        return Results.Unauthorized();
    var result = await db.Login(input.Username!, input.Password, ct);
    return result is null ? Results.Unauthorized() : Results.Ok(result);
}).RequireRateLimiting("login");
async Task<IResult> ApplyItems(OperationBatch input, HttpRequest request, Store db, CancellationToken ct)
{
    if (await db.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
    var device = Store.Device(request);
    if (input.Operations is not { Length: >= 1 and <= 20 } || input.Operations.Any(op => op is null ||
        op.OperationId == Guid.Empty || op.ItemId == Guid.Empty || op.BaseVersion < 0 ||
        op.Item is not null && (!op.Item.IsValid() || op.Item.Visibility == "device" && device is null)))
        return Results.BadRequest(new { error = "Invalid operation batch or item" });
    return Results.Ok(new { results = await db.Apply(account, device, input.Operations, ct) });
}
app.MapPost("/api/operations", ApplyItems);
app.MapPost("/api/device-items/operations", ApplyItems);
app.MapPost("/api/bookmark-icons/operations", ApplyItems);
app.MapPost("/api/favorite-summaries/operations", ApplyItems);
app.MapGet("/api/changes", async (long cursor, int limit, HttpRequest request, Store db, CancellationToken ct) =>
{
    if (await db.Authenticate(request, ct) is not Guid account) return Results.Unauthorized();
    if (cursor < 0 || limit is < 1 or > 100) return Results.BadRequest(new { error = "Invalid cursor or limit" });
    var page = await db.Changes(account, Store.Device(request), cursor, limit, ct);
    return page is null ? Results.BadRequest(new { error = "Cursor is ahead of the account" }) : Results.Ok(page);
});
app.MapClipboardHistory();
app.MapImageLibrary();
await app.RunAsync();

record Login(string? Username, string? Password);
record Session(Guid AccountId, string Token);
record OperationBatch(Operation[] Operations);
record Operation(Guid OperationId, Guid ItemId, [property: JsonRequired] long BaseVersion, [property: JsonRequired] Item? Item);
record Receipt(Guid OperationId, string Status, long Version);
record Change(Guid ItemId, long Version, Item? Item, DateTime? ExpiresAt,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] bool Hidden = false);
record Page(List<Change> Changes, long Cursor, bool HasMore);
record Item(string Kind, string Title, string Text, string Url, string[] Tags,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string? Visibility = null,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string? IconUrl = null,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string? Summary = null)
{
    public bool IsValid() => Title is { Length: <= 512 } && Text is { Length: <= 16384 } &&
        Url is { Length: <= 4096 } && Tags is { Length: <= 20 } &&
        (Visibility is null or "shared" or "device") &&
        (Summary is null || (Kind is "note" or "bookmark") && Summary.Length <= 2048 &&
            !string.IsNullOrWhiteSpace(Summary) && !Summary.Contains('\0')) &&
        (IconUrl is null || Kind == "bookmark" && IconUrl.Length <= 4096 && !IconUrl.Any(char.IsControl) &&
            Uri.TryCreate(IconUrl, UriKind.Absolute, out var icon) && icon.Scheme is "http" or "https" &&
            icon.Host.Length > 0 && icon.UserInfo.Length == 0) &&
        !Title.Contains('\0') && !Text.Contains('\0') && !Url.Contains('\0') &&
        Tags.All(tag => tag is { Length: > 0 and <= 64 } && !tag.Contains('\0')) && Kind switch
        {
            "bookmark" => !string.IsNullOrWhiteSpace(Title) && Uri.TryCreate(Url, UriKind.Absolute, out var address) &&
                address.Scheme is "http" or "https" && address.Host.Length > 0 && Text.Length == 0,
            "note" => !string.IsNullOrWhiteSpace(Text) && Url.Length == 0,
            "inbox" => Visibility != "device" && !string.IsNullOrWhiteSpace(Text) && Url.Length == 0 && Tags.Length == 0 && Title.Length == 0,
            "folder" or "file" or "command" => Visibility == "device" && !string.IsNullOrWhiteSpace(Title) &&
                !string.IsNullOrWhiteSpace(Text) && Url.Length == 0,
            _ => false
        };
}

sealed class Store(NpgsqlDataSource source)
{
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);
    private static readonly PasswordHasher<string> Passwords = new();
    private readonly string dummyHash = Passwords.HashPassword("missing", Convert.ToHexString(RandomNumberGenerator.GetBytes(32)));

    internal static bool ValidName(string? name) => name is { Length: >= 2 and <= 64 } &&
        name.All(character => char.IsAsciiLetterOrDigit(character) || character is '_' or '-' or '.');

    internal static Guid? Device(HttpRequest request) =>
        Guid.TryParseExact(request.Headers["X-ClipShelf-Device"].ToString(), "D", out var id) && id != Guid.Empty ? id : null;

    internal async Task Initialize()
    {
        await using var cmd = source.CreateCommand("""
            CREATE TABLE IF NOT EXISTS accounts (
                id uuid PRIMARY KEY, username text NOT NULL UNIQUE, password_hash text NOT NULL,
                last_sequence bigint NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS sessions (
                token_hash bytea PRIMARY KEY, account_id uuid NOT NULL REFERENCES accounts(id), expires_at timestamptz NOT NULL
            );
            CREATE TABLE IF NOT EXISTS items (
                account_id uuid NOT NULL REFERENCES accounts(id), id uuid NOT NULL,
                version bigint NOT NULL, body jsonb, expires_at timestamptz, PRIMARY KEY (account_id, id)
            );
            ALTER TABLE items ADD COLUMN IF NOT EXISTS visible_device uuid;
            CREATE INDEX IF NOT EXISTS items_due ON items(expires_at, account_id) WHERE expires_at IS NOT NULL;
            CREATE TABLE IF NOT EXISTS changes (
                account_id uuid NOT NULL REFERENCES accounts(id), sequence bigint NOT NULL, item_id uuid NOT NULL,
                PRIMARY KEY (account_id, sequence), FOREIGN KEY (account_id, item_id) REFERENCES items(account_id, id)
            );
            CREATE TABLE IF NOT EXISTS receipts (
                account_id uuid NOT NULL REFERENCES accounts(id), operation_id uuid NOT NULL,
                status text NOT NULL, version bigint NOT NULL, PRIMARY KEY (account_id, operation_id)
            );
            """);
        await cmd.ExecuteNonQueryAsync();
    }

    internal async Task Ping(CancellationToken ct)
    {
        await using var cmd = source.CreateCommand("SELECT 1");
        await cmd.ExecuteScalarAsync(ct);
    }

    internal async Task CreateUser(string username, string password)
    {
        username = username.ToLowerInvariant();
        await using var cmd = source.CreateCommand("INSERT INTO accounts (id, username, password_hash) VALUES ($1, $2, $3)");
        Bind(cmd, Guid.NewGuid(), username, Passwords.HashPassword(username, password));
        await cmd.ExecuteNonQueryAsync();
    }

    internal async Task<Session?> Login(string username, string password, CancellationToken ct)
    {
        username = username.ToLowerInvariant();
        await using var db = await source.OpenConnectionAsync(ct);
        await using var lookup = Command(db, null, "SELECT id, password_hash FROM accounts WHERE username=$1", username);
        Guid? account = null;
        var hash = dummyHash;
        await using (var reader = await lookup.ExecuteReaderAsync(ct))
        {
            if (await reader.ReadAsync(ct))
            {
                account = reader.GetGuid(0);
                hash = reader.GetString(1);
            }
        }
        if (Passwords.VerifyHashedPassword(username, hash, password) == PasswordVerificationResult.Failed || account is null)
            return null;
        var token = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        await using var add = Command(db, null,
            "INSERT INTO sessions VALUES ($1, $2, now() + interval '30 days')", Digest(token), account.Value);
        await add.ExecuteNonQueryAsync(ct);
        return new Session(account.Value, token);
    }

    internal async Task<Guid?> Authenticate(HttpRequest request, CancellationToken ct)
    {
        var header = request.Headers.Authorization.ToString();
        if (header.Length != 71 || !header.StartsWith("Bearer ", StringComparison.OrdinalIgnoreCase)) return null;
        await using var cmd = source.CreateCommand("SELECT account_id FROM sessions WHERE token_hash=$1 AND expires_at>now()");
        Bind(cmd, Digest(header[7..]));
        return await cmd.ExecuteScalarAsync(ct) as Guid?;
    }

    internal async Task<List<Receipt>> Apply(Guid account, Guid? device, Operation[] operations, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        await Lock(db, tx, account, ct);
        var now = await Now(db, tx, ct);
        await Expire(db, tx, account, now, ct);
        var results = new List<Receipt>(operations.Length);
        foreach (var op in operations)
        {
            await using var old = Command(db, tx,
                "SELECT status, version FROM receipts WHERE account_id=$1 AND operation_id=$2", account, op.OperationId);
            await using (var reader = await old.ExecuteReaderAsync(ct))
            {
                if (await reader.ReadAsync(ct))
                {
                    results.Add(new Receipt(op.OperationId, reader.GetString(0), reader.GetInt64(1)));
                    continue;
                }
            }
            await using var current = Command(db, tx,
                "SELECT version, expires_at, body->>'kind', visible_device, body->>'summary', body->>'text', body->>'url' FROM items WHERE account_id=$1 AND id=$2", account, op.ItemId);
            long version = 0;
            DateTime? expires = null;
            string? kind = null;
            Guid? visibleDevice = null;
            string? summary = null;
            string? previousText = null;
            string? previousUrl = null;
            await using (var reader = await current.ExecuteReaderAsync(ct))
            {
                if (await reader.ReadAsync(ct))
                {
                    version = reader.GetInt64(0);
                    if (!reader.IsDBNull(1)) expires = reader.GetDateTime(1);
                    if (!reader.IsDBNull(2)) kind = reader.GetString(2);
                    if (!reader.IsDBNull(3)) visibleDevice = reader.GetGuid(3);
                    if (!reader.IsDBNull(4))
                    {
                        summary = reader.GetString(4);
                        previousText = reader.GetString(5);
                        previousUrl = reader.GetString(6);
                    }
                }
            }
            var status = "conflict";
            if ((visibleDevice is null || visibleDevice == device) && version == op.BaseVersion &&
                (kind is null || op.Item is null || kind == op.Item.Kind))
            {
                version++;
                status = "applied";
                var item = op.Item;
                if (summary is not null && item is { Summary: null } && item.Text == previousText && item.Url == previousUrl)
                    item = item with { Summary = summary };
                await Save(db, tx, account, op.ItemId, version, item,
                    op.Item?.Kind == "inbox" ? expires ?? now.AddHours(24) : null,
                    op.Item is null ? visibleDevice : op.Item.Visibility == "device" ? device : null, ct);
            }
            await using var saveReceipt = Command(db, tx,
                "INSERT INTO receipts VALUES ($1, $2, $3, $4)", account, op.OperationId, status, version);
            await saveReceipt.ExecuteNonQueryAsync(ct);
            results.Add(new Receipt(op.OperationId, status, version));
        }
        await tx.CommitAsync(ct);
        return results;
    }

    internal async Task<Page?> Changes(Guid account, Guid? device, long cursor, int limit, CancellationToken ct)
    {
        await using var db = await source.OpenConnectionAsync(ct);
        await using var tx = await db.BeginTransactionAsync(ct);
        if (cursor > await Lock(db, tx, account, ct)) return null;
        await Expire(db, tx, account, await Now(db, tx, ct), ct);
        await using var cmd = Command(db, tx, """
            SELECT c.sequence, i.id, i.version,
                CASE WHEN i.visible_device IS NULL OR i.visible_device=$4 THEN i.body END,
                i.expires_at, i.visible_device IS NOT NULL AND i.visible_device<>$4
            FROM changes c
            JOIN items i ON i.account_id=c.account_id AND i.id=c.item_id
            WHERE c.account_id=$1 AND c.sequence>$2 ORDER BY c.sequence LIMIT $3
            """, account, cursor, limit + 1, device ?? Guid.Empty);
        var changes = new List<Change>(limit);
        var more = false;
        await using (var reader = await cmd.ExecuteReaderAsync(ct))
        {
            while (await reader.ReadAsync(ct))
            {
                if (changes.Count == limit) { more = true; break; }
                cursor = reader.GetInt64(0);
                changes.Add(new Change(reader.GetGuid(1), reader.GetInt64(2),
                    reader.IsDBNull(3) ? null : JsonSerializer.Deserialize<Item>(reader.GetString(3), Json),
                    reader.IsDBNull(4) ? null : reader.GetDateTime(4), device is not null && reader.GetBoolean(5)));
            }
        }
        await tx.CommitAsync(ct);
        return new Page(changes, cursor, more);
    }

    internal async Task Sweep(CancellationToken ct)
    {
        var accounts = new List<Guid>();
        await using var db = await source.OpenConnectionAsync(ct);
        await using (var cmd = Command(db, null, "SELECT DISTINCT account_id FROM items WHERE expires_at<=now()"))
        await using (var reader = await cmd.ExecuteReaderAsync(ct))
            while (await reader.ReadAsync(ct)) accounts.Add(reader.GetGuid(0));
        foreach (var account in accounts)
        {
            await using var tx = await db.BeginTransactionAsync(ct);
            await Lock(db, tx, account, ct);
            await Expire(db, tx, account, await Now(db, tx, ct), ct);
            await tx.CommitAsync(ct);
        }
        await using var sessions = Command(db, null, "DELETE FROM sessions WHERE expires_at<=now()");
        await sessions.ExecuteNonQueryAsync(ct);
    }

    private static async Task<long> Lock(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, CancellationToken ct)
    {
        await using var cmd = Command(db, tx, "SELECT last_sequence FROM accounts WHERE id=$1 FOR UPDATE", account);
        return (long)(await cmd.ExecuteScalarAsync(ct))!;
    }

    private static async Task<DateTime> Now(NpgsqlConnection db, NpgsqlTransaction tx, CancellationToken ct)
    {
        await using var cmd = Command(db, tx, "SELECT clock_timestamp()");
        return (DateTime)(await cmd.ExecuteScalarAsync(ct))!;
    }

    private static async Task Expire(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, DateTime now, CancellationToken ct)
    {
        var due = new List<(Guid Id, long Version)>();
        await using (var cmd = Command(db, tx,
            "SELECT id, version FROM items WHERE account_id=$1 AND expires_at<=$2 ORDER BY expires_at, id", account, now))
        await using (var reader = await cmd.ExecuteReaderAsync(ct))
            while (await reader.ReadAsync(ct)) due.Add((reader.GetGuid(0), reader.GetInt64(1)));
        foreach (var entry in due) await Save(db, tx, account, entry.Id, entry.Version + 1, null, null, null, ct);
    }

    private static async Task Save(NpgsqlConnection db, NpgsqlTransaction tx, Guid account, Guid id, long version,
        Item? item, DateTime? expires, Guid? visibleDevice, CancellationToken ct)
    {
        await using var upsert = Command(db, tx, """
            INSERT INTO items (account_id,id,version,body,expires_at,visible_device) VALUES ($1,$2,$3,$4,$5,$6)
            ON CONFLICT (account_id, id) DO UPDATE SET version=excluded.version, body=excluded.body,
                expires_at=excluded.expires_at, visible_device=excluded.visible_device
            """, account, id, version);
        upsert.Parameters.Add(new NpgsqlParameter { NpgsqlDbType = NpgsqlDbType.Jsonb,
            Value = item is null ? DBNull.Value : JsonSerializer.Serialize(item, Json) });
        upsert.Parameters.Add(new NpgsqlParameter { NpgsqlDbType = NpgsqlDbType.TimestampTz,
            Value = expires is null ? DBNull.Value : expires.Value });
        upsert.Parameters.Add(new NpgsqlParameter { NpgsqlDbType = NpgsqlDbType.Uuid,
            Value = visibleDevice is null ? DBNull.Value : visibleDevice.Value });
        await upsert.ExecuteNonQueryAsync(ct);
        await using var change = Command(db, tx, """
            WITH next AS (UPDATE accounts SET last_sequence=last_sequence+1 WHERE id=$1 RETURNING last_sequence)
            INSERT INTO changes SELECT $1, last_sequence, $2 FROM next
            """, account, id);
        await change.ExecuteNonQueryAsync(ct);
    }

    private static byte[] Digest(string value) => SHA256.HashData(Encoding.ASCII.GetBytes(value));

    private static NpgsqlCommand Command(NpgsqlConnection db, NpgsqlTransaction? tx, string sql, params object[] values)
    {
        var cmd = new NpgsqlCommand(sql, db, tx);
        Bind(cmd, values);
        return cmd;
    }

    private static void Bind(NpgsqlCommand cmd, params object[] values)
    {
        foreach (var value in values) cmd.Parameters.Add(new NpgsqlParameter { Value = value });
    }
}

sealed class ExpiryWorker(Store store, HistoryStore history, ILogger<ExpiryWorker> logger) : BackgroundService
{
    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        using var timer = new PeriodicTimer(TimeSpan.FromMinutes(1));
        while (await timer.WaitForNextTickAsync(stoppingToken))
        {
            try { await store.Sweep(stoppingToken); }
            catch (NpgsqlException error) { logger.LogError(error, "Could not sweep expired ClipShelf items"); }
            try { await history.Sweep(stoppingToken); }
            catch (NpgsqlException error) { logger.LogError(error, "Could not sweep expired clipboard history"); }
        }
    }
}
