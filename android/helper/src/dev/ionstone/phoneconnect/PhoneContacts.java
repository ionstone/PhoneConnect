package dev.ionstone.phoneconnect;

import android.content.AttributionSource;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Bundle;
import android.provider.ContactsContract;
import android.provider.ContactsContract.CommonDataKinds.Email;
import android.provider.ContactsContract.CommonDataKinds.Phone;
import android.provider.ContactsContract.CommonDataKinds.Photo;
import android.provider.ContactsContract.Contacts;
import android.provider.ContactsContract.Data;
import android.provider.ContactsContract.DisplayPhoto;
import android.util.Base64;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Method;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Set;

final class PhoneContacts {
    private static final int MAX_PHOTO_SIDE = 384;
    private static final int MAX_DISPLAY_PHOTO_BYTES = 4 * 1024 * 1024;

    private PhoneContacts() {
    }

    static void print() throws Exception {
        System.out.println("CONTACTS " + PhoneProvider.read(ContactsContract.AUTHORITY, PhoneContacts::read));
    }

    private static JSONArray read(Object provider, Method query, AttributionSource shell) throws Exception {
        Class<?> providerType = Class.forName("android.content.IContentProvider");
        Class<?> signalType = Class.forName("android.os.ICancellationSignal");
        Map<Long, Contact> contacts = new LinkedHashMap<>();
        Map<Long, Contact> photos = new HashMap<>();
        String[] contactColumns = {Contacts._ID, Contacts.DISPLAY_NAME_PRIMARY, Contacts.PHOTO_ID,
                Contacts.PHOTO_FILE_ID};
        try (Cursor rows = PhoneProvider.query(query, provider, shell, Contacts.CONTENT_URI, contactColumns, null)) {
            while (rows.moveToNext()) {
                Contact contact = new Contact(rows.getString(1), rows.getLong(3));
                contacts.put(rows.getLong(0), contact);
                if (!rows.isNull(2)) {
                    photos.put(rows.getLong(2), contact);
                }
            }
        }

        String[] dataColumns = {Data.CONTACT_ID, Data.MIMETYPE, Data.DATA1};
        Bundle filter = new Bundle();
        filter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, Data.MIMETYPE + " IN (?, ?)");
        filter.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                new String[]{Phone.CONTENT_ITEM_TYPE, Email.CONTENT_ITEM_TYPE});
        try (Cursor rows = PhoneProvider.query(query, provider, shell, Data.CONTENT_URI, dataColumns, filter)) {
            while (rows.moveToNext()) {
                Contact contact = contacts.get(rows.getLong(0));
                String value = rows.getString(2);
                if (contact != null && value != null && !value.trim().isEmpty()) {
                    Set<String> values = Phone.CONTENT_ITEM_TYPE.equals(rows.getString(1))
                            ? contact.numbers : contact.emails;
                    values.add(value.trim());
                }
            }
        }

        readDisplayPhotos(providerType, signalType, provider, shell, contacts.values());
        if (!photos.isEmpty()) {
            String[] photoColumns = {Data._ID, Photo.PHOTO};
            Bundle photoFilter = new Bundle();
            photoFilter.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, Data.MIMETYPE + " = ?");
            photoFilter.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                    new String[]{Photo.CONTENT_ITEM_TYPE});
            try (Cursor rows = PhoneProvider.query(query, provider, shell, Data.CONTENT_URI, photoColumns, photoFilter)) {
                while (rows.moveToNext()) {
                    Contact contact = photos.get(rows.getLong(0));
                    if (contact != null && contact.photo == null && !rows.isNull(1)) {
                        contact.photo = encodePhoto(rows.getBlob(1));
                    }
                }
            }
        }

        JSONArray result = new JSONArray();
        for (Contact contact : contacts.values()) {
            result.put(new JSONObject()
                    .put("name", contact.name)
                    .put("numbers", new JSONArray(contact.numbers))
                    .put("emails", new JSONArray(contact.emails))
                    .put("photo", contact.photo));
        }
        return result;
    }

    private static void readDisplayPhotos(Class<?> providerType, Class<?> signalType,
            Object provider, AttributionSource shell, Iterable<Contact> contacts) {
        Method openAsset;
        try {
            openAsset = providerType.getMethod("openAssetFile", AttributionSource.class,
                    Uri.class, String.class, signalType);
        } catch (ReflectiveOperationException unavailable) {
            return; // The thumbnail query also works on providers without this API.
        }

        for (Contact contact : contacts) {
            if (contact.photoFileId <= 0) {
                continue;
            }
            Uri uri = ContentUris.withAppendedId(DisplayPhoto.CONTENT_URI, contact.photoFileId);
            try (AssetFileDescriptor file = (AssetFileDescriptor)
                    openAsset.invoke(provider, shell, uri, "r", null)) {
                if (file != null) {
                    contact.photo = readDisplayPhoto(file);
                }
            } catch (ReflectiveOperationException | IOException unavailable) {
                // A missing or inaccessible display photo still has a thumbnail in the data table.
            }
        }
    }

    private static String readDisplayPhoto(AssetFileDescriptor file) throws IOException {
        if (file.getLength() > MAX_DISPLAY_PHOTO_BYTES) {
            return null;
        }
        try (InputStream stream = file.createInputStream()) {
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            byte[] buffer = new byte[8192];
            for (int size; (size = stream.read(buffer)) != -1; ) {
                if (bytes.size() + size > MAX_DISPLAY_PHOTO_BYTES) {
                    return null;
                }
                bytes.write(buffer, 0, size);
            }
            return encodePhoto(bytes.toByteArray());
        }
    }

    private static String encodePhoto(byte[] bytes) {
        BitmapFactory.Options options = new BitmapFactory.Options();
        options.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(bytes, 0, bytes.length, options);
        if (options.outWidth < 1 || options.outHeight < 1) {
            return null;
        }
        int longest = Math.max(options.outWidth, options.outHeight);
        options.inSampleSize = Math.max(1, Integer.highestOneBit(longest / MAX_PHOTO_SIDE));
        options.inJustDecodeBounds = false;
        Bitmap bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.length, options);
        if (bitmap == null) {
            return null;
        }
        longest = Math.max(bitmap.getWidth(), bitmap.getHeight());
        if (longest > MAX_PHOTO_SIDE) {
            Bitmap scaled = Bitmap.createScaledBitmap(bitmap,
                    Math.max(1, Math.round((float) bitmap.getWidth() * MAX_PHOTO_SIDE / longest)),
                    Math.max(1, Math.round((float) bitmap.getHeight() * MAX_PHOTO_SIDE / longest)), true);
            bitmap.recycle();
            bitmap = scaled;
        }
        ByteArrayOutputStream output = new ByteArrayOutputStream();
        boolean encoded = bitmap.compress(Bitmap.CompressFormat.JPEG, 94, output);
        bitmap.recycle();
        return encoded ? Base64.encodeToString(output.toByteArray(), Base64.NO_WRAP) : null;
    }

    private static final class Contact {
        final String name;
        final long photoFileId;
        final Set<String> numbers = new LinkedHashSet<>();
        final Set<String> emails = new LinkedHashSet<>();
        String photo;

        Contact(String name, long photoFileId) {
            this.name = name == null ? "" : name;
            this.photoFileId = photoFileId;
        }
    }
}
