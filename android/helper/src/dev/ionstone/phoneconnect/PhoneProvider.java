package dev.ionstone.phoneconnect;

import android.app.ActivityManager;
import android.content.AttributionSource;
import android.database.Cursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Process;

import java.lang.reflect.Method;

final class PhoneProvider {
    interface Reader<T> {
        T read(Object provider, Method query, AttributionSource shell) throws Exception;
    }

    private PhoneProvider() {
    }

    static <T> T read(String authority, Reader<T> reader) throws Exception {
        // Standalone shell processes have no registered application thread.
        Object manager = ActivityManager.class.getMethod("getService").invoke(null);
        Class<?> managerType = Class.forName("android.app.IActivityManager");
        int user = (int) ActivityManager.class.getMethod("getCurrentUser").invoke(null);
        IBinder token = new Binder();
        Object holder = managerType.getMethod("getContentProviderExternal", String.class,
                int.class, IBinder.class, String.class)
                .invoke(manager, authority, user, token, "PhoneConnect");
        if (holder == null) {
            throw new IllegalStateException("Phone provider unavailable");
        }
        try {
            Object provider = holder.getClass().getField("provider").get(holder);
            Method query = Class.forName("android.content.IContentProvider").getMethod("query",
                    AttributionSource.class, Uri.class, String[].class, Bundle.class,
                    Class.forName("android.os.ICancellationSignal"));
            AttributionSource shell = new AttributionSource.Builder(Process.myUid())
                    .setPackageName(ShellRuntime.PACKAGE_NAME).build();
            return reader.read(provider, query, shell);
        } finally {
            managerType.getMethod("removeContentProviderExternalAsUser", String.class,
                    IBinder.class, int.class).invoke(manager, authority, token, user);
        }
    }

    static Cursor query(Method query, Object provider, AttributionSource shell, Uri uri,
            String[] columns, Bundle args) throws Exception {
        Cursor rows = (Cursor) query.invoke(provider, shell, uri, columns, args, null);
        if (rows == null) {
            throw new IllegalStateException("Phone query unavailable");
        }
        return rows;
    }
}
