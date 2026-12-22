package dev.ionstone.phoneconnect;

import android.content.ContentResolver;
import android.database.Cursor;
import android.os.Bundle;
import android.provider.Telephony.Sms;
import android.telephony.SmsManager;
import android.telephony.SubscriptionManager;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;

final class PhoneMessages {
    private static final int MAX_MESSAGES = 500;
    private static final int WATCH_POLL_MS = 1200;
    private static final int WATCH_BATCH_LIMIT = 8;

    private PhoneMessages() {
    }

    static void watch() throws Exception {
        Thread stdinWatch = new Thread(() -> {
            try {
                while (System.in.read() != -1) {
                }
            } catch (Exception ignored) {
            }
            System.exit(0);
        }, "watch-messages-stdin");
        stdinWatch.setDaemon(true);
        stdinWatch.start();

        long lastSmsId = latestIncomingSmsId();
        boolean mmsAvailable = true;
        long lastMmsId = 0L;
        try {
            lastMmsId = PhoneMms.latestIncomingId();
        } catch (Exception unavailable) {
            mmsAvailable = false;
        }

        System.out.println("READY");
        System.out.flush();

        while (!Thread.currentThread().isInterrupted()) {
            Thread.sleep(WATCH_POLL_MS);
            List<JSONObject> smsList = incomingSmsSince(lastSmsId);
            for (JSONObject row : smsList) {
                String idStr = row.optString("id", "");
                if (idStr.startsWith("sms:")) {
                    long id = Long.parseLong(idStr.substring(4));
                    if (id > lastSmsId) lastSmsId = id;
                }
                System.out.println("MESSAGE " + row);
                System.out.flush();
            }
            if (mmsAvailable) {
                try {
                    List<JSONObject> mmsList = PhoneMms.incomingSince(lastMmsId, WATCH_BATCH_LIMIT);
                    for (JSONObject row : mmsList) {
                        String idStr = row.optString("id", "");
                        if (idStr.startsWith("mms:")) {
                            long id = Long.parseLong(idStr.substring(4));
                            if (id > lastMmsId) lastMmsId = id;
                        }
                        System.out.println("MESSAGE " + row);
                        System.out.flush();
                    }
                } catch (Exception unavailable) {
                    mmsAvailable = false;
                }
            }
        }
    }

    private static long latestIncomingSmsId() throws Exception {
        return PhoneProvider.read("sms", (provider, query, shell) -> {
            Bundle filter = new Bundle();
            filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION,
                    "type = 1 AND address IS NOT NULL");
            filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "_id DESC");
            try (Cursor rows = PhoneProvider.query(query, provider, shell, Sms.CONTENT_URI,
                    new String[]{Sms._ID}, filter)) {
                return rows.moveToNext() ? rows.getLong(0) : 0L;
            }
        });
    }

    private static List<JSONObject> incomingSmsSince(long afterId) throws Exception {
        return PhoneProvider.read("sms", (provider, query, shell) -> {
            String[] columns = {Sms._ID, Sms.THREAD_ID, Sms.ADDRESS, Sms.BODY, Sms.DATE, Sms.TYPE};
            Bundle filter = new Bundle();
            filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION,
                    "type = 1 AND address IS NOT NULL AND _id > ?");
            filter.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                    new String[]{Long.toString(afterId)});
            filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "_id ASC");
            List<JSONObject> messages = new ArrayList<>();
            try (Cursor rows = PhoneProvider.query(query, provider, shell, Sms.CONTENT_URI, columns, filter)) {
                while (messages.size() < WATCH_BATCH_LIMIT && rows.moveToNext()) {
                    messages.add(new JSONObject()
                            .put("id", "sms:" + rows.getLong(0))
                            .put("thread", rows.getLong(1))
                            .put("address", rows.getString(2))
                            .put("body", rows.isNull(3) ? "" : rows.getString(3))
                            .put("date", rows.getLong(4))
                            .put("kind", rows.getInt(5)));
                }
            }
            return messages;
        });
    }

    static void print() throws Exception {
        List<JSONObject> result = PhoneProvider.read("sms", (provider, query, shell) -> {
            String[] columns = {Sms.THREAD_ID, Sms.ADDRESS, Sms.BODY, Sms.DATE, Sms.TYPE};
            Bundle filter = new Bundle();
            filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION,
                    "type IN (1, 2, 4, 5, 6) AND address IS NOT NULL");
            filter.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "date DESC, _id DESC");
            List<JSONObject> messages = new ArrayList<>();
            try (Cursor rows = PhoneProvider.query(query, provider, shell, Sms.CONTENT_URI, columns, filter)) {
                while (messages.size() < MAX_MESSAGES && rows.moveToNext()) {
                    messages.add(new JSONObject()
                            .put("thread", rows.getLong(0))
                            .put("address", rows.getString(1))
                            .put("body", rows.isNull(2) ? "" : rows.getString(2))
                            .put("date", rows.getLong(3))
                            .put("kind", rows.getInt(4)));
                }
            }
            return messages;
        });
        long oldest = result.size() < MAX_MESSAGES ? 0 : result.get(result.size() - 1).getLong("date");
        try {
            result.addAll(PhoneMms.recent(oldest, MAX_MESSAGES));
        } catch (Exception unavailable) {
            // Some phones grant shell access to SMS only. Keep the usable inbox.
            System.out.println("MMS_UNAVAILABLE");
        }
        result.sort(Comparator.comparingLong((JSONObject row) -> row.optLong("date")).reversed());
        System.out.println("MESSAGES " + new JSONArray(result.subList(0, Math.min(MAX_MESSAGES, result.size()))));
    }

    static void send() throws Exception {
        // Read a single JSON request from the Mac. The body never enters a shell command.
        BufferedReader input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        JSONObject request = new JSONObject(input.readLine());
        String number = request.getString("number");
        String body = request.getString("body");
        if (!number.matches("[+]?[0-9]{1,20}") || body.trim().isEmpty() || body.length() > 1600) {
            System.out.println("SMS INVALID");
            return;
        }
        // app_process does not run the framework startup that registers telephony services.
        try {
            Class.forName("android.app.ActivityThread").getMethod("initializeMainlineModules").invoke(null);
        } catch (NoSuchMethodException olderAndroid) {
            // Older releases initialize telephony directly.
        }
        ShellRuntime.install();
        int subscription = SubscriptionManager.getDefaultSmsSubscriptionId();
        if (!SubscriptionManager.isValidSubscriptionId(subscription)) {
            System.out.println("SMS NO_SIM");
            return;
        }
        SmsManager sms = SmsManager.getDefault().createForSubscriptionId(subscription);
        ArrayList<String> parts = sms.divideMessage(body);
        if (parts.size() == 1) {
            sms.sendTextMessage(number, null, body, null, null);
        } else {
            sms.sendMultipartTextMessage(number, null, parts, null, null);
        }
        System.out.println("SMS SUBMITTED");
    }
}
