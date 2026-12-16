-- P04 only: indexed AgentBench with atomically maintained count projections.
-- Single tenant, one transaction per call. The benchmark only submits
-- canonical commands. The clock row also serializes writers.
CREATE TABLE ab_config (indexed boolean NOT NULL);
INSERT INTO ab_config VALUES (:'indexed'::boolean);
CREATE TABLE ab_clock (rev bigint NOT NULL);
INSERT INTO ab_clock VALUES (0);
CREATE TABLE ab_actor (name text PRIMARY KEY, registered bigint, floor_rev bigint DEFAULT 0, open_n bigint NOT NULL DEFAULT 0, peer_n bigint NOT NULL DEFAULT 0);
CREATE TABLE ab_log (rev bigint PRIMARY KEY, command text, actor text, token text);
CREATE UNIQUE INDEX ON ab_log(actor, token) WHERE token IS NOT NULL;
CREATE TABLE ab_task (
    id text PRIMARY KEY, owner_id text, worker text, expected text,
    deadline bigint, report text, rev bigint, state text, reason text, body text
);
CREATE INDEX ON ab_task(deadline, id) WHERE state='PENDING' AND deadline IS NOT NULL;
CREATE TABLE ab_open (member text, task text, body text, PRIMARY KEY(member, task));
CREATE TABLE ab_peer (member text, peer text, n bigint, PRIMARY KEY(member, peer));
CREATE TABLE ab_feed (member text, rev bigint, body text, PRIMARY KEY(member, rev));

-- The scan variant indexes membership but classifies conflicts on read.
DO $$
BEGIN
    IF NOT (SELECT indexed FROM ab_config) THEN
        CREATE INDEX ON ab_task(owner_id, id);
        CREATE INDEX ON ab_task(worker, id);
    END IF;
END $$;

CREATE FUNCTION ab_publish(c ab_task, event text, delta integer, indexed_mode boolean)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    person text;
    other_id text;
    dropped bigint;
    peer_delta integer;
    peer_count bigint;
BEGIN
    FOREACH person IN ARRAY ARRAY[c.owner_id, c.worker] LOOP
        other_id := CASE person WHEN c.owner_id THEN c.worker ELSE c.owner_id END;
        IF indexed_mode THEN
            peer_delta := 0;
            IF delta = -1 THEN
                DELETE FROM ab_open WHERE member=person AND task=c.id;
                UPDATE ab_peer SET n=n-1 WHERE member=person AND peer=other_id;
                DELETE FROM ab_peer WHERE member=person AND peer=other_id AND n=0;
                IF FOUND THEN peer_delta := -1; END IF;
            ELSE
                INSERT INTO ab_open VALUES(person, c.id, c.body)
                ON CONFLICT(member, task) DO UPDATE SET body=excluded.body;
                IF delta = 1 THEN
                    INSERT INTO ab_peer VALUES(person, other_id, 1)
                    ON CONFLICT(member, peer) DO UPDATE SET n=ab_peer.n+1
                    RETURNING n INTO peer_count;
                    IF peer_count=1 THEN peer_delta := 1; END IF;
                END IF;
            END IF;
            IF delta <> 0 THEN
                UPDATE ab_actor SET open_n=open_n+delta, peer_n=peer_n+peer_delta WHERE name=person;
            END IF;
        END IF;
        INSERT INTO ab_feed VALUES(person, c.rev, event || ' ' || c.body);
        DELETE FROM ab_feed WHERE member=person AND rev=(
            SELECT f.rev FROM ab_feed f WHERE f.member=person
            ORDER BY f.rev DESC OFFSET 64 LIMIT 1
        ) RETURNING rev INTO dropped;
        IF FOUND THEN
            UPDATE ab_actor SET floor_rev=dropped WHERE name=person;
        END IF;
    END LOOP;
    PERFORM pg_notify('ab_events', concat_ws(' ', c.rev, c.owner_id, c.worker));
END $$;

CREATE FUNCTION ab(command_line text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p text[] := string_to_array(command_line, ' ');
    op text := p[1];
    principal text := p[2];
    verb text := p[4];
    c ab_task;
    actor_row ab_actor;
    receipt ab_log;
    current_rev bigint;
    indexed_mode boolean;
    was_open boolean := false;
    now_open boolean;
    event text;
    history_line text := command_line;
    items text;
    peers bigint;
BEGIN
    IF op = 'LOG' THEN
        RETURN (SELECT 'OK' || string_agg('|' || rev || ' ' || command, '' ORDER BY rev)
                FROM ab_log WHERE rev BETWEEN p[2]::bigint AND p[3]::bigint);
    END IF;
    SELECT indexed INTO indexed_mode FROM ab_config;
    IF op IN ('EDIT', 'REGISTER', 'TICK') THEN
        SELECT rev INTO current_rev FROM ab_clock FOR UPDATE;
    ELSE
        SELECT rev INTO current_rev FROM ab_clock;
    END IF;
    IF op <> 'TICK' THEN
        SELECT * INTO actor_row FROM ab_actor WHERE name=principal;
        IF NOT FOUND AND op <> 'REGISTER' THEN RETURN 'ERR UNREGISTERED'; END IF;
    END IF;
    IF op = 'COUNT' THEN
        RETURN concat_ws(' ', 'OK', current_rev, actor_row.open_n, actor_row.peer_n);
    ELSIF op = 'READ' THEN
        IF indexed_mode THEN
            peers := actor_row.peer_n;
            SELECT string_agg('|' || body, '' ORDER BY task) INTO items
                FROM ab_open WHERE member=principal;
        ELSE
            SELECT count(DISTINCT CASE WHEN owner_id=principal THEN worker ELSE owner_id END),
                   string_agg('|' || body, '' ORDER BY id)
            INTO peers, items FROM ab_task
            WHERE (owner_id=principal OR worker=principal) AND state <> 'WITHDRAWN'
              AND (state='OVERDUE' OR (report IS NOT NULL AND report <> expected));
        END IF;
        RETURN 'OK ' || current_rev || ' ' || peers || coalesce(items, '');
    ELSIF op = 'WATCH' THEN
        IF p[3]::bigint < actor_row.floor_rev OR p[3]::bigint > current_rev THEN
            RETURN 'ERR RESYNC';
        END IF;
        SELECT string_agg('|' || body, '' ORDER BY rev) INTO items FROM ab_feed
            WHERE member=principal AND rev > p[3]::bigint;
        RETURN 'OK ' || current_rev || coalesce(items, '');
    ELSIF op = 'GET' THEN
        SELECT body INTO items FROM ab_task WHERE id=p[3] AND principal IN (owner_id, worker);
        RETURN coalesce(items, 'ERR NOT_FOUND');
    END IF;

    current_rev := current_rev + 1;
    IF op = 'REGISTER' THEN
        IF actor_row.name IS NOT NULL THEN RETURN 'OK ' || actor_row.registered; END IF;
        INSERT INTO ab_actor(name, registered) VALUES(principal, current_rev);
    ELSIF op = 'TICK' THEN
        SELECT * INTO c FROM ab_task WHERE state='PENDING' AND deadline<=p[2]::bigint
            ORDER BY deadline, id LIMIT 1;
        IF NOT FOUND THEN RETURN 'OK'; END IF;
        c.state := 'OVERDUE';
        c.reason := 'DEADLINE';
        history_line := 'DUE ' || c.id || ' ' || p[2];
    ELSIF op = 'EDIT' THEN
        SELECT * INTO receipt FROM ab_log WHERE actor=principal AND token=p[3];
        IF FOUND THEN
            IF receipt.command <> command_line THEN RETURN 'ERR KEY_REUSE'; END IF;
            RETURN 'OK ' || receipt.rev;
        END IF;
        SELECT * INTO c FROM ab_task WHERE id=p[5];
        IF verb='EXPECT' THEN
            IF p[6]=principal OR NOT EXISTS(SELECT FROM ab_actor WHERE name=p[6]) THEN
                RETURN 'ERR EXECUTOR';
            END IF;
            IF c.id IS NOT NULL THEN RETURN 'ERR ID_IN_USE'; END IF;
            c.id := p[5];
            c.owner_id := principal;
            c.worker := p[6];
            c.expected := p[7];
            c.deadline := nullif(p[8], '-')::bigint;
            c.state := 'PENDING';
            c.reason := '-';
        ELSE
            IF c.id IS NULL OR principal NOT IN (c.owner_id, c.worker) THEN
                RETURN 'ERR NOT_FOUND';
            END IF;
            IF (verb='WITHDRAW') <> (principal=c.owner_id) THEN RETURN 'ERR ACCESS'; END IF;
            IF c.state='WITHDRAWN' THEN RETURN 'ERR WITHDRAWN'; END IF;
            was_open := c.state IN ('MISMATCHED', 'OVERDUE');
            IF verb='WITHDRAW' THEN
                c.state := 'WITHDRAWN';
                c.reason := '-';
            ELSE
                IF verb='REPORT' THEN
                    IF c.report IS NOT NULL THEN RETURN 'ERR STALE'; END IF;
                    c.report := p[6];
                ELSIF verb='CORRECT' THEN
                    IF c.report IS NULL OR c.rev <> p[6]::bigint THEN RETURN 'ERR STALE'; END IF;
                    c.report := p[7];
                ELSE
                    RETURN 'ERR SYNTAX';
                END IF;
                c.state := CASE WHEN c.expected=c.report THEN 'RESOLVED' ELSE 'MISMATCHED' END;
                c.reason := CASE WHEN c.state='RESOLVED' THEN '-'
                    WHEN c.report IN ('FAILED','UNKNOWN') THEN c.report
                    WHEN split_part(c.expected, ':', 1) <> split_part(c.report, ':', 1) THEN 'TYPE'
                    ELSE 'VALUE' END;
            END IF;
        END IF;
    ELSE
        RETURN 'ERR SYNTAX';
    END IF;

    UPDATE ab_clock SET rev=current_rev;
    INSERT INTO ab_log VALUES(current_rev, history_line, principal,
                              CASE WHEN op='EDIT' THEN p[3] END);
    IF op <> 'REGISTER' THEN
        c.rev := current_rev;
        c.body := concat_ws(' ', c.rev, c.id, c.owner_id, c.worker, c.expected,
            coalesce(c.report, 'MISSING'), coalesce(c.deadline::text, '-'),
            'exact-v1', c.state, c.reason);
        INSERT INTO ab_task SELECT c.* ON CONFLICT(id) DO UPDATE SET
            report=c.report, rev=c.rev, state=c.state, reason=c.reason, body=c.body;
        now_open := c.state IN ('MISMATCHED', 'OVERDUE');
        event := CASE WHEN c.state='OVERDUE' THEN 'OVERDUE'
            WHEN was_open AND now_open THEN 'CHANGED' WHEN now_open THEN 'OPENED'
            WHEN was_open THEN 'RESOLVED' END;
        IF event IS NOT NULL THEN
            PERFORM ab_publish(c, event, now_open::integer - was_open::integer, indexed_mode);
        END IF;
    END IF;
    RETURN CASE WHEN op='TICK' THEN 'OK' ELSE 'OK ' || current_rev END;
END $$;
