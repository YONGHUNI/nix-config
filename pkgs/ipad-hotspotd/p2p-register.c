/* Register a P2P GO with sd-bus. The passphrase is read from stdin,
 * never from argv or the environment. Do not print D-Bus error payloads. */
#define _DEFAULT_SOURCE
#include <systemd/sd-bus.h>
#include <stdio.h>
#include <string.h>
#include <stdint.h>

int main(int argc, char **argv) {
    sd_bus *bus = NULL;
    sd_bus_message *message = NULL, *reply = NULL;
    sd_bus_error error = SD_BUS_ERROR_NULL;
    char secret[25] = {0};
    const char *path = NULL;
    int result = 1;
    if (argc != 5) return 2; /* owner, parent object, SSID, GO device address */
    if (fread(secret, 1, sizeof secret, stdin) != 24 || ferror(stdin)) goto done;
    if (strspn(secret, "0123456789abcdef") != 24) goto done;
    if (sd_bus_open_system(&bus) < 0) goto done;
    if (sd_bus_message_new_method_call(bus, &message, argv[1], argv[2],
            "fi.w1.wpa_supplicant1.Interface.P2PDevice", "AddPersistentGroup") < 0) goto done;
    if (sd_bus_message_sensitive(message) < 0) goto done;
    if (sd_bus_message_open_container(message, 'a', "{sv}") < 0) goto done;
    if (sd_bus_message_append(message, "{sv}", "ssid", "s", argv[3]) < 0 ||
        sd_bus_message_append(message, "{sv}", "psk", "s", secret) < 0 ||
        sd_bus_message_append(message, "{sv}", "mode", "i", (int32_t)3) < 0 ||
        sd_bus_message_append(message, "{sv}", "bssid", "s", argv[4]) < 0 ||
        sd_bus_message_close_container(message) < 0) goto done;
    explicit_bzero(secret, sizeof secret);
    if (sd_bus_call(bus, message, 5000000, &error, &reply) < 0) goto done;
    if (sd_bus_message_read(reply, "o", &path) <= 0 || !path) goto done;
    if (puts(path) == EOF || fflush(stdout) == EOF) goto done;
    result = 0;
done:
    explicit_bzero(secret, sizeof secret);
    sd_bus_error_free(&error);
    sd_bus_message_unref(reply);
    sd_bus_message_unref(message);
    sd_bus_unref(bus);
    if (result != 0) fputs("P2P persistent group registration failed\n", stderr);
    return result;
}
