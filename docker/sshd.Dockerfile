# Throwaway SSH bastion for integration tests. Never use outside tests.
FROM alpine:3.20
RUN apk add --no-cache openssh \
 && ssh-keygen -A \
 && adduser -D -s /bin/sh kh \
 && echo "kh:kh-ssh-pass" | chpasswd \
 && mkdir -p /etc/ssh/authorized_keys \
 && printf '%s\n' \
    'PasswordAuthentication yes' \
    'KbdInteractiveAuthentication no' \
    'PubkeyAuthentication yes' \
    'AuthorizedKeysFile /etc/ssh/authorized_keys/%u' \
    'AllowTcpForwarding yes' \
    'PermitRootLogin no' \
    'StrictModes no' \
    > /etc/ssh/sshd_config.d/keyharbor.conf \
 && grep -q '^Include /etc/ssh/sshd_config.d' /etc/ssh/sshd_config || sed -i '1i Include /etc/ssh/sshd_config.d/*.conf' /etc/ssh/sshd_config
EXPOSE 22
CMD ["/usr/sbin/sshd", "-D", "-e"]
