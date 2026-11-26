# App replay

Build: `sh tests/spike/provider-stub/run-harness.sh`

Passed: 2/8

Fallback rate: not reported by this build

## Failing cases

### 03-chat

Arguments: `POST /v1/chat/completions`

status:

```diff
expected 200, got 503
```

header access-control-allow-origin:

```diff
- *
(missing)
```

body:

```diff
- {"id":"chatcmpl-spike-fixed","object":"chat.completion","created":1795000000,"model":"spike-model","choices":[{"index":0,"message":{"role":"assistant","content":"pong"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2007,"completion_tokens":1,"total_tokens":2008}}
+ {"error":{"message":"[openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b/spike-model] [502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999) (reset after 30s)"}}
```

effects:

```diff
  ⋮
  INSERT INTO _meta VALUES('schemaVersion','1');
  INSERT INTO _meta VALUES('backupSchemaVersion','2');
  INSERT INTO _meta VALUES('appVersion','0.5.123');
- INSERT INTO _meta VALUES('totalRequestsLifetime','1');
  CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
  CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
- INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""}}','[..]','[..]');
+ INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unavailable","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""},"modelLock_spike-model":"[..]","lastError":"[502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999)","errorCode":502,"lastErrorAt":"[..]","backoffLevel":0}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000001','anthropic','apikey','spike-anthropic',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000002','openai','apikey','spike-openai',NULL,2,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  ⋮
  CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
  CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
- INSERT INTO usageHistory VALUES(1,'[..]','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','spike-model','c4128e7a-fd9f-489c-a0b6-4bacfec57007','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',7,1,0,'ok','{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
  CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
- INSERT INTO usageDaily VALUES('2026-11-25','{"requests":1,"promptTokens":7,"completionTokens":1,"cost":0,"byProvider":{"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0}},"byModel":{"spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"byAccount":{"c4128e7a-fd9f-489c-a0b6-4bacfec57007":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"endpoint":"/v1/chat/completions","rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"cachedTokens":0}');
  CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
- PRAGMA writable_schema=ON;
- CREATE TABLE IF NOT EXISTS sqlite_sequence(name,seq);
- DELETE FROM sqlite_sequence;
- INSERT INTO sqlite_sequence VALUES('usageHistory',1);
  CREATE INDEX idx_pc_provider ON providerConnections(provider);
  CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);
  CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);
  ⋮
  CREATE INDEX idx_rd_provider ON requestDetails(provider);
  CREATE INDEX idx_rd_model ON requestDetails(model);
  CREATE INDEX idx_rd_conn ON requestDetails(connectionId);
- PRAGMA writable_schema=OFF;
  COMMIT;
```

### example-001-get-v1

Arguments: `GET /v1/models`

effects:

```diff
  ⋮
  INSERT INTO _meta VALUES('schemaVersion','1');
  INSERT INTO _meta VALUES('backupSchemaVersion','2');
  INSERT INTO _meta VALUES('appVersion','0.5.123');
- INSERT INTO _meta VALUES('totalRequestsLifetime','1');
  CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
  CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
- INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""}}','[..]','[..]');
+ INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unavailable","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""},"modelLock_spike-model":"[..]","lastError":"[502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999)","errorCode":502,"lastErrorAt":"[..]","backoffLevel":0}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000001','anthropic','apikey','spike-anthropic',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000002','openai','apikey','spike-openai',NULL,2,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  ⋮
  CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
  CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
- INSERT INTO usageHistory VALUES(1,'[..]','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','spike-model','c4128e7a-fd9f-489c-a0b6-4bacfec57007','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',7,1,0,'ok','{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
  CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
- INSERT INTO usageDaily VALUES('2026-11-25','{"requests":1,"promptTokens":7,"completionTokens":1,"cost":0,"byProvider":{"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0}},"byModel":{"spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"byAccount":{"c4128e7a-fd9f-489c-a0b6-4bacfec57007":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"endpoint":"/v1/chat/completions","rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"cachedTokens":0}');
  CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
- PRAGMA writable_schema=ON;
- CREATE TABLE IF NOT EXISTS sqlite_sequence(name,seq);
- DELETE FROM sqlite_sequence;
- INSERT INTO sqlite_sequence VALUES('usageHistory',1);
  CREATE INDEX idx_pc_provider ON providerConnections(provider);
  CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);
  CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);
  ⋮
  CREATE INDEX idx_rd_provider ON requestDetails(provider);
  CREATE INDEX idx_rd_model ON requestDetails(model);
  CREATE INDEX idx_rd_conn ON requestDetails(connectionId);
- PRAGMA writable_schema=OFF;
  COMMIT;
```

### example-002-get-v1

Arguments: `GET /v1/models`

effects:

```diff
  ⋮
  INSERT INTO _meta VALUES('schemaVersion','1');
  INSERT INTO _meta VALUES('backupSchemaVersion','2');
  INSERT INTO _meta VALUES('appVersion','0.5.123');
- INSERT INTO _meta VALUES('totalRequestsLifetime','1');
  CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
  CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
- INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""}}','[..]','[..]');
+ INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unavailable","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""},"modelLock_spike-model":"[..]","lastError":"[502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999)","errorCode":502,"lastErrorAt":"[..]","backoffLevel":0}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000001','anthropic','apikey','spike-anthropic',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000002','openai','apikey','spike-openai',NULL,2,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  ⋮
  CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
  CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
- INSERT INTO usageHistory VALUES(1,'[..]','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','spike-model','c4128e7a-fd9f-489c-a0b6-4bacfec57007','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',7,1,0,'ok','{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
  CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
- INSERT INTO usageDaily VALUES('2026-11-25','{"requests":1,"promptTokens":7,"completionTokens":1,"cost":0,"byProvider":{"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0}},"byModel":{"spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"byAccount":{"c4128e7a-fd9f-489c-a0b6-4bacfec57007":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"endpoint":"/v1/chat/completions","rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"}},"cachedTokens":0}');
  CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
- PRAGMA writable_schema=ON;
- CREATE TABLE IF NOT EXISTS sqlite_sequence(name,seq);
- DELETE FROM sqlite_sequence;
- INSERT INTO sqlite_sequence VALUES('usageHistory',1);
  CREATE INDEX idx_pc_provider ON providerConnections(provider);
  CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);
  CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);
  ⋮
  CREATE INDEX idx_rd_provider ON requestDetails(provider);
  CREATE INDEX idx_rd_model ON requestDetails(model);
  CREATE INDEX idx_rd_conn ON requestDetails(connectionId);
- PRAGMA writable_schema=OFF;
  COMMIT;
```

### p01-anthropic

Arguments: `POST /v1/chat/completions`

effects:

```diff
  ⋮
  INSERT INTO _meta VALUES('schemaVersion','1');
  INSERT INTO _meta VALUES('backupSchemaVersion','2');
  INSERT INTO _meta VALUES('appVersion','0.5.123');
- INSERT INTO _meta VALUES('totalRequestsLifetime','2');
+ INSERT INTO _meta VALUES('totalRequestsLifetime','1');
  CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
  CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
- INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""}}','[..]','[..]');
+ INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unavailable","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""},"modelLock_spike-model":"[..]","lastError":"[502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999)","errorCode":502,"lastErrorAt":"[..]","backoffLevel":0}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000001','anthropic','apikey','spike-anthropic',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000002','openai','apikey','spike-openai',NULL,2,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  ⋮
  CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
  CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
- INSERT INTO usageHistory VALUES(1,'[..]','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','spike-model','c4128e7a-fd9f-489c-a0b6-4bacfec57007','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',7,1,0,'ok','{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
- INSERT INTO usageHistory VALUES(2,'[..]','anthropic','claude-sonnet-4-20250514','cccccccc-0000-0000-0000-000000000001','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',3,2,3.9e-05,'ok','{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
+ INSERT INTO usageHistory VALUES(1,'[..]','anthropic','claude-sonnet-4-20250514','cccccccc-0000-0000-0000-000000000001','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',3,2,3.9e-05,'ok','{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
  CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
- INSERT INTO usageDaily VALUES('2026-11-25','{"requests":2,"promptTokens":10,"completionTokens":3,"cost":0.000039,"byProvider":{"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0},"anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039}},"byModel":{"spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byAccount":{"c4128e7a-fd9f-489c-a0b6-4bacfec57007":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"cccccccc-0000-0000-0000-000000000001":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"},"sk-1e90ac866a1a1b3a-q18urz-6203949c|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"endpoint":"/v1/chat/completions","rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"/v1/chat/completions|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"endpoint":"/v1/chat/completions","rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"cachedTokens":0}');
+ INSERT INTO usageDaily VALUES('2026-11-26','{"requests":1,"promptTokens":3,"completionTokens":2,"cost":0.000039,"byProvider":{"anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039}},"byModel":{"claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byAccount":{"cccccccc-0000-0000-0000-000000000001":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"endpoint":"/v1/chat/completions","rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"cachedTokens":0}');
  CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
  PRAGMA writable_schema=ON;
  CREATE TABLE IF NOT EXISTS sqlite_sequence(name,seq);
  DELETE FROM sqlite_sequence;
- INSERT INTO sqlite_sequence VALUES('usageHistory',2);
+ INSERT INTO sqlite_sequence VALUES('usageHistory',1);
  CREATE INDEX idx_pc_provider ON providerConnections(provider);
  CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);
  CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);
  ⋮
```

### p02-openai

Arguments: `POST /v1/chat/completions`

effects:

```diff
  ⋮
  INSERT INTO _meta VALUES('schemaVersion','1');
  INSERT INTO _meta VALUES('backupSchemaVersion','2');
  INSERT INTO _meta VALUES('appVersion','0.5.123');
- INSERT INTO _meta VALUES('totalRequestsLifetime','2');
+ INSERT INTO _meta VALUES('totalRequestsLifetime','1');
  CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
  CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
- INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""}}','[..]','[..]');
+ INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unavailable","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""},"modelLock_spike-model":"[..]","lastError":"[502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999)","errorCode":502,"lastErrorAt":"[..]","backoffLevel":0}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000001','anthropic','apikey','spike-anthropic',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000002','openai','apikey','spike-openai',NULL,2,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  ⋮
  CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
  CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
- INSERT INTO usageHistory VALUES(1,'[..]','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','spike-model','c4128e7a-fd9f-489c-a0b6-4bacfec57007','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',7,1,0,'ok','{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
- INSERT INTO usageHistory VALUES(2,'[..]','anthropic','claude-sonnet-4-20250514','cccccccc-0000-0000-0000-000000000001','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',3,2,3.9e-05,'ok','{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
+ INSERT INTO usageHistory VALUES(1,'[..]','anthropic','claude-sonnet-4-20250514','cccccccc-0000-0000-0000-000000000001','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',3,2,3.9e-05,'ok','{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
  CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
- INSERT INTO usageDaily VALUES('2026-11-25','{"requests":2,"promptTokens":10,"completionTokens":3,"cost":0.000039,"byProvider":{"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0},"anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039}},"byModel":{"spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byAccount":{"c4128e7a-fd9f-489c-a0b6-4bacfec57007":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"cccccccc-0000-0000-0000-000000000001":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"},"sk-1e90ac866a1a1b3a-q18urz-6203949c|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"endpoint":"/v1/chat/completions","rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"/v1/chat/completions|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"endpoint":"/v1/chat/completions","rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"cachedTokens":0}');
+ INSERT INTO usageDaily VALUES('2026-11-26','{"requests":1,"promptTokens":3,"completionTokens":2,"cost":0.000039,"byProvider":{"anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039}},"byModel":{"claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byAccount":{"cccccccc-0000-0000-0000-000000000001":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"endpoint":"/v1/chat/completions","rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"cachedTokens":0}');
  CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
  PRAGMA writable_schema=ON;
  CREATE TABLE IF NOT EXISTS sqlite_sequence(name,seq);
  DELETE FROM sqlite_sequence;
- INSERT INTO sqlite_sequence VALUES('usageHistory',2);
+ INSERT INTO sqlite_sequence VALUES('usageHistory',1);
  CREATE INDEX idx_pc_provider ON providerConnections(provider);
  CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);
  CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);
  ⋮
```

### p03-openai-stream

Arguments: `POST /v1/chat/completions`

effects:

```diff
  ⋮
  INSERT INTO _meta VALUES('schemaVersion','1');
  INSERT INTO _meta VALUES('backupSchemaVersion','2');
  INSERT INTO _meta VALUES('appVersion','0.5.123');
- INSERT INTO _meta VALUES('totalRequestsLifetime','2');
+ INSERT INTO _meta VALUES('totalRequestsLifetime','1');
  CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
  CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
- INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""}}','[..]','[..]');
+ INSERT INTO providerConnections VALUES('c4128e7a-fd9f-489c-a0b6-4bacfec57007','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','apikey','spike-conn',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unavailable","providerSpecificData":{"prefix":"spike","apiType":"chat","baseUrl":"http://127.0.0.1:20999/v1","nodeName":"Spike","connectionProxyEnabled":false,"connectionProxyUrl":"","connectionNoProxy":""},"modelLock_spike-model":"[..]","lastError":"[502]: fetch failed (cause: ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:20999)","errorCode":502,"lastErrorAt":"[..]","backoffLevel":0}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000001','anthropic','apikey','spike-anthropic',NULL,1,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  INSERT INTO providerConnections VALUES('cccccccc-0000-0000-0000-000000000002','openai','apikey','spike-openai',NULL,2,1,'{"apiKey":"stub-key","testStatus":"unknown","providerSpecificData":{}}','[..]','[..]');
  CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  ⋮
  CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
  CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
  CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
- INSERT INTO usageHistory VALUES(1,'[..]','openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b','spike-model','c4128e7a-fd9f-489c-a0b6-4bacfec57007','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',7,1,0,'ok','{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
- INSERT INTO usageHistory VALUES(2,'[..]','anthropic','claude-sonnet-4-20250514','cccccccc-0000-0000-0000-000000000001','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',3,2,3.9e-05,'ok','{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
+ INSERT INTO usageHistory VALUES(1,'[..]','anthropic','claude-sonnet-4-20250514','cccccccc-0000-0000-0000-000000000001','sk-1e90ac866a1a1b3a-q18urz-6203949c','/v1/chat/completions',3,2,3.9e-05,'ok','{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5,"cached_tokens":0,"cache_creation_input_tokens":0}','{}');
  CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
- INSERT INTO usageDaily VALUES('2026-11-25','{"requests":2,"promptTokens":10,"completionTokens":3,"cost":0.000039,"byProvider":{"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0},"anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039}},"byModel":{"spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byAccount":{"c4128e7a-fd9f-489c-a0b6-4bacfec57007":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"cccccccc-0000-0000-0000-000000000001":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"},"sk-1e90ac866a1a1b3a-q18urz-6203949c|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|spike-model|openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b":{"requests":1,"promptTokens":7,"completionTokens":1,"cachedTokens":0,"cost":0,"endpoint":"/v1/chat/completions","rawModel":"spike-model","provider":"openai-compatible-chat-e7e534f9-4739-47fc-a18b-afb08150344b"},"/v1/chat/completions|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"endpoint":"/v1/chat/completions","rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"cachedTokens":0}');
+ INSERT INTO usageDaily VALUES('2026-11-26','{"requests":1,"promptTokens":3,"completionTokens":2,"cost":0.000039,"byProvider":{"anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039}},"byModel":{"claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byAccount":{"cccccccc-0000-0000-0000-000000000001":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"byApiKey":{"sk-1e90ac866a1a1b3a-q18urz-6203949c|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"rawModel":"claude-sonnet-4-20250514","provider":"anthropic","apiKey":"sk-1e90ac866a1a1b3a-q18urz-6203949c"}},"byEndpoint":{"/v1/chat/completions|claude-sonnet-4-20250514|anthropic":{"requests":1,"promptTokens":3,"completionTokens":2,"cachedTokens":0,"cost":0.000039,"endpoint":"/v1/chat/completions","rawModel":"claude-sonnet-4-20250514","provider":"anthropic"}},"cachedTokens":0}');
  CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
  PRAGMA writable_schema=ON;
  CREATE TABLE IF NOT EXISTS sqlite_sequence(name,seq);
  DELETE FROM sqlite_sequence;
- INSERT INTO sqlite_sequence VALUES('usageHistory',2);
+ INSERT INTO sqlite_sequence VALUES('usageHistory',1);
  CREATE INDEX idx_pc_provider ON providerConnections(provider);
  CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);
  CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);
  ⋮
```
