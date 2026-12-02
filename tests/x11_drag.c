/* Send an unmodified drag and Copy action only to the test xterm's text widget. */
#include <X11/Xlib.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    Display *d = XOpenDisplay(NULL);
    if (!d || argc != 2)
        return EXIT_FAILURE;
    Window win = strtoul(argv[1], NULL, 0);
    Window child, root = DefaultRootWindow(d);
    int x, y;
    while (XTranslateCoordinates(d, win, win, 2, 2, &x, &y, &child) && child != None)
        win = child;

    XWindowAttributes attr;
    if (!XGetWindowAttributes(d, win, &attr))
        return EXIT_FAILURE;
    int cell = attr.width / 80; /* xterm runs with 80 columns and 24 rows */
    int start = 3 * cell + 1; /* one digit and two gutter cells */
    int end = start + 6 * cell;
    y = (attr.height / 24) / 2;
    XEvent event = {.xbutton = {.display = d, .window = win, .root = root,
                                .same_screen = True, .button = Button1,
                                .x = start, .y = y, .type = ButtonPress}};
    XTranslateCoordinates(d, win, root, start, y, &event.xbutton.x_root, &event.xbutton.y_root, &child);
    XSendEvent(d, win, False, ButtonPressMask, &event);
    XEvent motion = {.xmotion = {.type = MotionNotify, .display = d, .window = win,
                                 .root = root, .same_screen = True,
                                 .state = Button1Mask, .x = end, .y = y}};
    XTranslateCoordinates(d, win, root, end, y, &motion.xmotion.x_root, &motion.xmotion.y_root, &child);
    XSendEvent(d, win, False, Button1MotionMask | PointerMotionMask, &motion);
    event.xbutton.x = end;
    event.xbutton.x_root = motion.xmotion.x_root;
    event.xbutton.type = ButtonRelease;
    event.xbutton.state = Button1Mask;
    XSendEvent(d, win, False, ButtonReleaseMask, &event);
    event.xbutton.type = ButtonPress;
    event.xbutton.button = Button3;
    event.xbutton.state = 0;
    XSendEvent(d, win, False, ButtonPressMask, &event);
    event.xbutton.type = ButtonRelease;
    event.xbutton.state = Button3Mask;
    XSendEvent(d, win, False, ButtonReleaseMask, &event);
    XCloseDisplay(d);
    return EXIT_SUCCESS;
}
