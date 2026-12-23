import QtQuick 2.6
import Sailfish.Silica 1.0

// A subagent's session, pushed from its parent's tool row: the same chat,
// read only. Swiping back shows the parent again.
Page {
    id: page

    property var appWindow
    // The subagent's session, and its task for the header.
    property string sessionId
    property string title

    // The stack depth this page was shown at. A pop leaves the stack
    // shallower; a page pushed on top (an image) leaves it deeper.
    property int shownAt: 0

    allowedOrientations: Orientation.All

    onStatusChanged: {
        if (status === PageStatus.Active && shownAt === 0)
            shownAt = pageStack.depth
        else if (status === PageStatus.Inactive && shownAt > 0 && pageStack.depth < shownAt)
            appWindow.closeSubsession(sessionId)
    }
    // A page popped before it was ever active (a swipe back during the push)
    // never sees the pop above; its destruction closes it instead. Closing
    // twice does nothing.
    Component.onDestruction: if (appWindow) appWindow.closeSubsession(sessionId)

    // Its own lines: the page it was pushed from keeps showing its chat
    // while this one slides over it, and on the way back.
    ListModel { id: feedModel }
    property alias feed: feedModel

    ChatPage {
        anchors.fill: parent
        appWindow: page.appWindow
        readOnly: true
        title: page.title
        feed: feedModel
    }

    BusyIndicator {
        anchors.centerIn: parent
        size: BusyIndicatorSize.Large
        running: feedModel.count === 0
    }
}
