printf '%s|%u\n' "%n %v" 7; n=0; n=$((n+1)); echo "n=$n"; false; echo "rc=$?"
