# -*- mode: sh -*-
# Sailjail profile for harbour-opencode (opencode server + agent shell).
#
# Sailjail already whitelists the app's own Sailjail directories
# (~/.config/harbour-opencode, ~/.cache/harbour-opencode,
# ~/.local/share/harbour-opencode) and /usr/share/harbour-opencode. The
# bundled opencode binary and its voice helpers live in the runtime
# subdirectory of the app data dir (the root filesystem is too small).

# opencode stores its own XDG config/cache/data/state outside the app dirs.
whitelist ${HOME}/.config/opencode
whitelist ${HOME}/.cache/opencode
whitelist ${HOME}/.local/share/opencode
whitelist ${HOME}/.local/state/opencode

# Default opencode workspace ("Working directory" in Settings). Additional
# workspaces under Documents/Downloads/etc. are covered by UserDirs.
whitelist ${HOME}/opencode-home

# Base.permission's disable-common.inc blacklists busybox (Sailfish's /bin
# and /usr/bin commands are busybox applets) and Sailjail runs the app with
# --private-bin. Agent shell commands need a usable tool set.
noblacklist /usr/local/bin/busybox
noblacklist /usr/bin/busybox
noblacklist /bin/busybox
private-bin sh,bash,ash,busybox,ls,cat,echo,printf,true,false,test,expr,env,printenv,which,pwd,id,whoami,groups,date,uname,hostid,uptime,free,df,du,ps,pgrep,pidof,pkill,killall,top,pstree,nice,nohup,sleep,timeout,watch,stat,readlink,realpath,basename,dirname,mkdir,rmdir,rm,mv,cp,ln,link,unlink,touch,chmod,chown,chgrp,install,mktemp,patch,diff,cmp,comm,find,xargs,grep,egrep,fgrep,sed,awk,cut,tr,sort,uniq,wc,head,tail,nl,paste,fold,expand,unexpand,tac,seq,split,shuf,tee,od,md5sum,sha1sum,sha256sum,sha512sum,cksum,sum,base64,base32,gzip,gunzip,zcat,tar,unzip,zip,curl,wget,git,python3,python,perl,ruby,node,npm,npx,bun,gcc,g++,cc,make,cmake,pkg-config,cargo,rustc,opencode,sqlite3,jq,parec,paplay,pactl,pulseaudio,gst-launch-1.0,vi,vim,nano,less,more,man,strings,file,xxd,hexdump,xdg-open,invoker,dbus-send,gdbus,xdg-mime
