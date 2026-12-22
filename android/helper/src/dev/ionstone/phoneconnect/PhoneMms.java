package dev.ionstone.phoneconnect;

import android.content.AttributionSource;
import android.content.ContentResolver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.Telephony.Mms;

import org.json.JSONObject;

import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.StringJoiner;

/** MMS and rich-chat copies published by the phone's messaging app. */
final class PhoneMms {
    private PhoneMms() {
    }

    static List<JSONObject> recent(long oldestMs, int limit) throws Exception {
        Bundle filter = new Bundle();
        // MMS dates are seconds. Include user messages and skip delivery/read reports.
        filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION,
                "msg_box IN (1, 2, 4) AND m_type IN (128, 132) AND date >= ?");
        filter.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                new String[]{Long.toString(oldestMs / 1000)});
        filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "date DESC, _id DESC");
        return queryMessages(filter, limit, false);
    }

    static long latestIncomingId() throws Exception {
        return PhoneProvider.read("mms", (provider, query, shell) -> {
            Bundle filter = new Bundle();
            filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION,
                    "msg_box = 1 AND m_type = 132");
            filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "_id DESC");
            try (Cursor rows = PhoneProvider.query(query, provider, shell, Mms.CONTENT_URI,
                    new String[]{Mms._ID}, filter)) {
                return rows.moveToNext() ? rows.getLong(0) : 0L;
            }
        });
    }

    static List<JSONObject> incomingSince(long afterId, int limit) throws Exception {
        Bundle filter = new Bundle();
        filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION,
                "msg_box = 1 AND m_type = 132 AND _id > ?");
        filter.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                new String[]{Long.toString(afterId)});
        filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "_id ASC");
        return queryMessages(filter, limit, true);
    }

    private static List<JSONObject> queryMessages(Bundle filter, int limit, boolean includeId)
            throws Exception {
        Map<Long, JSONObject> records = PhoneProvider.read("mms", (provider, query, shell) -> {
            Map<Long, JSONObject> messages = new LinkedHashMap<>();
            String[] columns = {Mms._ID, Mms.THREAD_ID, Mms.DATE, Mms.MESSAGE_BOX};
            try (Cursor rows = PhoneProvider.query(query, provider, shell, Mms.CONTENT_URI, columns, filter)) {
                while (messages.size() < limit && rows.moveToNext()) {
                    JSONObject row = new JSONObject()
                            .put("thread", rows.getLong(1))
                            .put("date", rows.getLong(2) * 1000L)
                            .put("kind", rows.getInt(3));
                    if (includeId) row.put("id", "mms:" + rows.getLong(0));
                    messages.put(rows.getLong(0), row);
                }
            }
            if (!messages.isEmpty()) readParts(provider, query, shell, messages);
            return messages;
        });
        if (!records.isEmpty()) {
            // If an incoming MMS/RCS part hasn't finished committing yet, retry parts once.
            boolean missingBody = includeId && records.values().stream().anyMatch(row -> !row.has("body"));
            if (missingBody) {
                Thread.sleep(250);
                PhoneProvider.read("mms", (provider, query, shell) -> {
                    readParts(provider, query, shell, records);
                    return null;
                });
            }
            Set<Long> threads = new LinkedHashSet<>();
            for (JSONObject row : records.values()) threads.add(row.getLong("thread"));
            Map<Long, String> addresses = threadAddresses(threads);
            for (JSONObject row : records.values()) {
                row.put("address", addresses.getOrDefault(row.getLong("thread"), "Unknown recipient"));
                if (!row.has("body")) row.put("body", "Multimedia message");
            }
        }
        return new ArrayList<>(records.values());
    }

    private static void readParts(Object provider, Method query, AttributionSource shell,
            Map<Long, JSONObject> messages) throws Exception {
        Bundle filter = byIds("mid", messages.keySet());
        filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "mid, seq, _id");
        String[] columns = {Mms.Part.MSG_ID, Mms.Part.CONTENT_TYPE, Mms.Part.TEXT};
        try (Cursor rows = PhoneProvider.query(query, provider, shell,
                Uri.parse("content://mms/part"), columns, filter)) {
            while (rows.moveToNext()) {
                JSONObject message = messages.get(rows.getLong(0));
                String type = rows.getString(1);
                if (message == null || type == null || type.equals("application/smil")) continue;
                String text = type.equals("text/plain") ? rows.getString(2) : null;
                if (text == null || text.isEmpty()) {
                    if (type.equals("text/plain")) continue;
                    text = type.startsWith("image/") ? "[Photo]" : type.startsWith("video/") ? "[Video]"
                            : type.startsWith("audio/") ? "[Audio]" : "[Attachment]";
                }
                String body = message.optString("body");
                message.put("body", body.isEmpty() ? text : body + "\n" + text);
            }
        }
    }

    // Use Android's thread participants for both directions. An outgoing MMS's From
    // address belongs to the phone, and a group must never resolve to a single SMS target.
    private static Map<Long, String> threadAddresses(Set<Long> threads) throws Exception {
        return PhoneProvider.read("mms-sms", (provider, query, shell) -> {
            Map<Long, String[]> participants = new HashMap<>();
            Set<Long> recipients = new LinkedHashSet<>();
            Uri conversations = Uri.parse("content://mms-sms/conversations?simple=true");
            try (Cursor rows = PhoneProvider.query(query, provider, shell, conversations,
                    new String[]{"_id", "recipient_ids"}, byIds("_id", threads))) {
                while (rows.moveToNext()) {
                    if (!threads.contains(rows.getLong(0)) || rows.isNull(1)) continue;
                    String[] ids = rows.getString(1).trim().split("\\s+");
                    for (String id : ids) {
                        if (!id.isEmpty()) recipients.add(Long.parseLong(id));
                    }
                    participants.put(rows.getLong(0), ids);
                }
            }
            Map<String, String> numbers = new HashMap<>();
            if (!recipients.isEmpty()) {
                try (Cursor rows = PhoneProvider.query(query, provider, shell,
                        Uri.parse("content://mms-sms/canonical-addresses"),
                        new String[]{"_id", "address"}, byIds("_id", recipients))) {
                    while (rows.moveToNext()) {
                        if (!rows.isNull(1)) numbers.put(rows.getString(0), rows.getString(1));
                    }
                }
            }
            Map<Long, String> addresses = new HashMap<>();
            for (Map.Entry<Long, String[]> entry : participants.entrySet()) {
                StringJoiner names = new StringJoiner(", ");
                for (String id : entry.getValue()) names.add(numbers.getOrDefault(id, "Unknown recipient"));
                addresses.put(entry.getKey(), names.toString());
            }
            return addresses;
        });
    }

    private static Bundle byIds(String column, Set<Long> ids) {
        // These IDs are longs read from the provider. Inlining them also avoids SQLite's
        // bind-variable limit for conversations with many recipients.
        StringJoiner values = new StringJoiner(",");
        for (long id : ids) values.add(Long.toString(id));
        Bundle filter = new Bundle();
        filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, column + " IN (" + values + ")");
        return filter;
    }
}
