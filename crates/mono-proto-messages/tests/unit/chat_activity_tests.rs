use super::*;
use mono_proto::latest::api::{InputPeer, InputPeerEmptyConstructor};

#[test]
fn activity_requests_keep_topic_and_upload_progress() {
    let peer = InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {});
    let upload = chat_activity_request(peer.clone(), 42, ChatActivity::UploadPhoto(36));
    assert_eq!(upload.flags, 1);
    assert_eq!(upload.top_msg_id, Some(42));
    assert!(matches!(*upload.action, SendMessageAction::SendMessageUploadPhotoAction(photo) if photo.progress == 36));

    let stop = chat_activity_request(peer, 0, ChatActivity::Cancel);
    assert_eq!(stop.flags, 0);
    assert_eq!(stop.top_msg_id, None);
    assert!(matches!(*stop.action, SendMessageAction::SendMessageCancelAction(_)));
}
